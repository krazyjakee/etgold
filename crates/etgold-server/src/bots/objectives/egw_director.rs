use std::collections::{BTreeMap, HashMap};

use etgold_physics::bg_classes::{WP_BINOCULARS, WP_MORTAR, WP_SMOKE_MARKER};
use glam::{Vec2, Vec3};

use super::scoring::{BotStrategicProfile, FIRE_SUPPORT_MIN_CLUSTER, TacticalRole};
use crate::bots::classes::DYNAMITE_SAFE_DISTANCE;
use crate::bots::classic_modes::{
    ArmedDynamite, BotHintSpot, BotHintSpotKind, ClassicBotHints, DefendingTeamOverride,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::objectives::{
    BotMapObjective, MapObjectives, ObjectiveEffect, ObjectiveKind, ObjectiveTeamRule,
};
use crate::world::tokenize_entity_string;

/// Golden angle in radians (~137.5°) for uniform low-discrepancy angular distribution around an
/// objective assault or defensive perimeter ring.
const GOLDEN_ANGLE_RAD: f32 = 2.399_963_2;

/// Maximum `egw_win_objectives` IDs parsed from `worldspawn` (matching `vehicles/host/round.rs`).
const MAX_WIN_OBJECTIVES: usize = 64;

/// Maximum `.bot.toml` tactical spots retained on an [`EgwObjectiveMap`].
const MAX_STORED_HINT_SPOTS: usize = 256;

/// Default sentinel `order` base for non-win objectives so win objectives always sort first unless
/// overridden via `.bot.toml`.
const NON_WIN_ORDER_BASE: usize = 10_000;

/// High-level strategic posture derived for a team on a non-territory `.egw` objective map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectiveTeamPosture {
    /// Must complete win objectives (destroy enemy destructibles / construct attacker objectives).
    Attacker,
    /// Must prevent attackers from completing win objectives until timelimit (defend / rebuild /
    /// defuse).
    Defender,
    /// Symmetric or mixed-objective map where both teams balance offense and defense.
    Balanced,
}

/// Static metadata for one `egw_objective` combined with optional `egw_win_objectives` /
/// `.bot.toml` overrides.
#[derive(Debug, Clone, PartialEq)]
pub struct EgwObjectiveSpec {
    /// Declaration index inside [`EgwObjectiveMap::objectives`].
    pub index: usize,
    /// Unique `objective_id`.
    pub id: String,
    /// Human-readable display name (`objective_name`, else `id`).
    pub name: String,
    /// World origin in Z-up Quake units.
    pub origin: Vec3,
    /// Yaw in degrees.
    pub yaw_deg: f32,
    /// Server interaction radius.
    pub radius: f32,
    /// Construction / destruction archetype.
    pub kind: ObjectiveKind,
    /// Owning / building team rule.
    pub team: ObjectiveTeamRule,
    /// Whether destroyed destructibles can be rebuilt / built constructibles can be destroyed.
    pub rebuildable: bool,
    /// Whether Covert Ops satchels can destroy this objective.
    pub satchel: bool,
    /// Gameplay side-effect (`CommandPost`, `Bridge`, `VehicleDepot`, `RadarIntel`, `None`).
    pub effect: ObjectiveEffect,
    /// Local-space solid boxes (for surface proximity checks).
    pub solid_boxes: Vec<(Vec3, Vec3)>,
    /// `true` when listed in `egw_win_objectives` or promoted via `.bot.toml`.
    pub is_win_objective: bool,
    /// Priority ordering index (lower numbers are prioritized first).
    pub order: usize,
    /// Priority weight multiplier from `.bot.toml` (default `1.0`).
    pub priority_weight: f32,
    /// Escort / defensive perimeter ring radius in Quake units.
    pub perimeter_radius: f32,
    /// `false` when explicitly disabled via `.bot.toml`.
    pub enabled: bool,
}

/// Map-level objective metadata parsed from a non-territory `.egw` entity string and optional
/// `maps/<name>.bot.toml` hints.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EgwObjectiveMap {
    /// Authored `worldspawn` `egw_defending_team` (or `.bot.toml` override).
    pub defending_team: Option<BotTeam>,
    /// Authored `worldspawn` `egw_win_objectives` IDs (or `.bot.toml` override).
    pub win_objectives: Vec<String>,
    /// All parsed `egw_objective` definitions on this map.
    pub objectives: Vec<EgwObjectiveSpec>,
    /// Optional `.bot.toml` `[[spot]]` hints usable by objective-mode defenders and attackers.
    pub hint_spots: Vec<BotHintSpot>,
    /// Optional attacking-team offense share override from `.bot.toml`.
    pub offense_ratio_override: Option<f32>,
    /// Optional defending-team defense share override from `.bot.toml`.
    pub defense_ratio_override: Option<f32>,
    /// `true` when `.bot.toml` explicitly sets `defending_team = "none"` / `"balanced"`.
    pub force_balanced: bool,
}

impl EgwObjectiveMap {
    /// Parse `worldspawn` (`egw_defending_team`, `egw_win_objectives`) and all `egw_objective`
    /// entities from `entity_string`.
    #[must_use]
    pub fn from_entity_string(entity_string: &str) -> Self {
        let (defending_team, win_objectives) = parse_worldspawn_objective_rules(entity_string);
        let parsed = MapObjectives::from_entity_string(entity_string);
        let objectives = parsed
            .objectives()
            .iter()
            .enumerate()
            .map(|(index, obj)| {
                let win_pos = win_objectives
                    .iter()
                    .position(|w| w.eq_ignore_ascii_case(&obj.def.id));
                let perimeter_radius = (obj.def.radius + 200.0).clamp(240.0, 560.0);
                EgwObjectiveSpec {
                    index,
                    id: obj.def.id.clone(),
                    name: obj.def.name.clone(),
                    origin: obj.def.origin,
                    yaw_deg: obj.def.yaw_deg,
                    radius: obj.def.radius,
                    kind: obj.def.kind,
                    team: obj.def.team,
                    rebuildable: obj.def.rebuildable,
                    satchel: obj.def.satchel,
                    effect: obj.def.effect,
                    solid_boxes: obj.def.solid_boxes.clone(),
                    is_win_objective: win_pos.is_some(),
                    order: win_pos.unwrap_or(NON_WIN_ORDER_BASE + index),
                    priority_weight: 1.0,
                    perimeter_radius,
                    enabled: true,
                }
            })
            .collect();

        Self {
            defending_team,
            win_objectives,
            objectives,
            hint_spots: Vec::new(),
            offense_ratio_override: None,
            defense_ratio_override: None,
            force_balanced: false,
        }
    }

    /// Returns `true` if this map defines at least one enabled `egw_objective`.
    #[inline]
    #[must_use]
    pub fn has_objectives(&self) -> bool {
        self.objectives.iter().any(|o| o.enabled)
    }

    /// Look up an objective specification by `objective_id` (case-insensitive).
    #[must_use]
    pub fn objective_by_id(&self, id: &str) -> Option<&EgwObjectiveSpec> {
        self.objectives
            .iter()
            .find(|o| o.id.eq_ignore_ascii_case(id))
    }

    /// Apply optional `maps/<name>.bot.toml` overrides and tactical spots to this map without
    /// breaking maps that lack a `.bot.toml` file.
    pub fn apply_hints(&mut self, hints: &ClassicBotHints) {
        self.hint_spots = hints
            .spots
            .iter()
            .take(MAX_STORED_HINT_SPOTS)
            .cloned()
            .collect();

        if let Some(def_override) = hints.objectives.defending_team {
            match def_override {
                DefendingTeamOverride::Axis => {
                    self.defending_team = Some(BotTeam::Axis);
                    self.force_balanced = false;
                }
                DefendingTeamOverride::Allies => {
                    self.defending_team = Some(BotTeam::Allies);
                    self.force_balanced = false;
                }
                DefendingTeamOverride::None => {
                    self.defending_team = None;
                    self.force_balanced = true;
                }
            }
        }

        if let Some(ref win_ids) = hints.objectives.win_objectives {
            self.win_objectives = win_ids.clone();
            for spec in &mut self.objectives {
                let win_pos = self
                    .win_objectives
                    .iter()
                    .position(|w| w.eq_ignore_ascii_case(&spec.id));
                spec.is_win_objective = win_pos.is_some();
                spec.order = win_pos.unwrap_or(NON_WIN_ORDER_BASE + spec.index);
            }
        }

        if let Some(r) = hints.objectives.offense_ratio {
            self.offense_ratio_override = Some(r.clamp(0.2, 1.0));
        }
        if let Some(r) = hints.objectives.defense_ratio {
            self.defense_ratio_override = Some(r.clamp(0.2, 1.0));
        }

        for ov in &hints.objectives.overrides {
            let Some(spec) = self
                .objectives
                .iter_mut()
                .find(|o| o.id.eq_ignore_ascii_case(&ov.id))
            else {
                continue;
            };
            if let Some(priority) = ov.priority {
                spec.priority_weight = priority.clamp(0.1, 5.0);
            }
            if let Some(is_win) = ov.is_win_objective {
                spec.is_win_objective = is_win;
                if is_win {
                    if !self
                        .win_objectives
                        .iter()
                        .any(|w| w.eq_ignore_ascii_case(&spec.id))
                    {
                        self.win_objectives.push(spec.id.clone());
                    }
                    if ov.order.is_none() && spec.order >= NON_WIN_ORDER_BASE {
                        spec.order = self.win_objectives.len().saturating_sub(1);
                    }
                } else {
                    self.win_objectives
                        .retain(|w| !w.eq_ignore_ascii_case(&spec.id));
                    if ov.order.is_none() && spec.order < NON_WIN_ORDER_BASE {
                        spec.order = NON_WIN_ORDER_BASE + spec.index;
                    }
                }
            }
            if let Some(order) = ov.order {
                spec.order = order;
            }
            if let Some(radius) = ov.perimeter_radius {
                spec.perimeter_radius = radius.clamp(96.0, 2_048.0);
            }
            if let Some(enabled) = ov.enabled {
                spec.enabled = enabled;
            }
        }
    }

    /// Derive attacker vs. defender posture for `team` cleanly from `egw_defending_team`,
    /// `egw_win_objectives`, and objective team/kind rules (100% map-agnostic).
    #[must_use]
    pub fn team_posture(&self, team: BotTeam) -> ObjectiveTeamPosture {
        if !matches!(team, BotTeam::Axis | BotTeam::Allies) || self.force_balanced {
            return ObjectiveTeamPosture::Balanced;
        }
        if let Some(defending) = self.defending_team {
            return if defending == team {
                ObjectiveTeamPosture::Defender
            } else {
                ObjectiveTeamPosture::Attacker
            };
        }

        // Match `vehicles/host/round.rs::objective_round_winner`: when `egw_defending_team` is
        // absent, infer the attacking team from `egw_win_objectives` (if unanimous).
        if let Some(attacker) = infer_unanimous_attacker(
            self.objectives
                .iter()
                .filter(|o| o.enabled && o.is_win_objective),
        ) {
            return if attacker == team {
                ObjectiveTeamPosture::Attacker
            } else {
                ObjectiveTeamPosture::Defender
            };
        }

        // Fallback when neither `egw_defending_team` nor `egw_win_objectives` is authored:
        // infer posture if all enabled `egw_objective` definitions point to a single attacking
        // side.
        if let Some(attacker) =
            infer_unanimous_attacker(self.objectives.iter().filter(|o| o.enabled))
        {
            return if attacker == team {
                ObjectiveTeamPosture::Attacker
            } else {
                ObjectiveTeamPosture::Defender
            };
        }

        ObjectiveTeamPosture::Balanced
    }

    /// Correlate static [`EgwObjectiveSpec`] entries with live [`BotMapObjective`] snapshots
    /// returned by [`MapObjectives::bot_targets`].
    #[must_use]
    pub fn match_live_objectives<'a>(
        &self,
        live_objectives: &'a [BotMapObjective],
    ) -> Vec<Option<&'a BotMapObjective>> {
        let mut matched: Vec<Option<&'a BotMapObjective>> = vec![None; self.objectives.len()];
        let mut used = vec![false; live_objectives.len()];
        let mut cursor = 0usize;

        // Pass 1: exact origin + radius + yaw match preserving declaration order.
        for (idx, spec) in self.objectives.iter().enumerate() {
            let find_exact = |mut range: std::ops::Range<usize>, used: &[bool]| -> Option<usize> {
                range.find(|&j| {
                    if used[j] {
                        return false;
                    }
                    let live = &live_objectives[j];
                    live.pos.distance_squared(spec.origin) <= 1.0
                        && (live.radius - spec.radius).abs() <= 0.5
                        && (live.yaw_deg - spec.yaw_deg).abs() <= 0.5
                })
            };
            if let Some(j) = find_exact(cursor..live_objectives.len(), &used)
                .or_else(|| find_exact(0..cursor, &used))
            {
                used[j] = true;
                matched[idx] = Some(&live_objectives[j]);
                cursor = j + 1;
            }
        }

        // Pass 2: proximity fallback (<= 4u) for unmatched specs (e.g. synthetic test snapshots).
        for (idx, spec) in self.objectives.iter().enumerate() {
            if matched[idx].is_some() {
                continue;
            }
            if let Some((j, _)) = live_objectives
                .iter()
                .enumerate()
                .filter(|&(j, live)| !used[j] && live.pos.distance_squared(spec.origin) <= 16.0)
                .min_by(|(_, a), (_, b)| {
                    a.pos
                        .distance_squared(spec.origin)
                        .total_cmp(&b.pos.distance_squared(spec.origin))
                })
            {
                used[j] = true;
                matched[idx] = Some(&live_objectives[j]);
            }
        }

        matched
    }

    /// Look up the live [`BotMapObjective`] corresponding to `objective_index`, if currently
    /// buildable or destroyable.
    #[must_use]
    pub fn live_objective_for<'a>(
        &self,
        objective_index: usize,
        live_objectives: &'a [BotMapObjective],
    ) -> Option<&'a BotMapObjective> {
        self.match_live_objectives(live_objectives)
            .get(objective_index)
            .copied()
            .flatten()
    }

    /// Returns `true` if `live` corresponds to an enabled win objective on this map.
    #[must_use]
    pub fn is_live_win_objective(&self, live: &BotMapObjective) -> bool {
        self.objectives.iter().any(|spec| {
            spec.enabled
                && spec.is_win_objective
                && live.pos.distance_squared(spec.origin) <= 16.0
        })
    }
}

/// Concrete tactical directive emitted by [`EgwObjectiveDirector`] for one bot on a non-territory
/// `.egw` objective map.
#[derive(Debug, Clone, PartialEq)]
pub enum EgwObjectiveDirective {
    /// Engineer builds or rebuilds an active `egw_objective` (no 6000u range cap).
    BuildObjective {
        objective_id: String,
        objective_index: usize,
        work_pos: Vec3,
        is_win_objective: bool,
    },
    /// Engineer plants dynamite (or Covert Ops tosses satchel when `satchel_ok`) on an active
    /// `egw_objective` (no 6000u range cap).
    DestroyObjective {
        objective_id: String,
        objective_index: usize,
        work_pos: Vec3,
        is_win_objective: bool,
        satchel_ok: bool,
    },
    /// Engineer sprints across the map to defuse hostile armed dynamite.
    DefuseDynamite {
        dynamite_pos: Vec3,
        fuse_remaining_ms: u32,
    },
    /// Medic, Soldier, Field Ops, or Covert Ops escorts an attacking engineer pushing an active
    /// objective.
    EscortEngineer {
        engineer_client_num: i32,
        objective_id: String,
        objective_index: usize,
        target_pos: Vec3,
        is_win_objective: bool,
    },
    /// Non-engineer (or supporting engineer) pushes an active attack objective or guards friendly
    /// armed dynamite.
    AssaultObjective {
        objective_id: String,
        objective_index: usize,
        stand_pos: Vec3,
        objective_pos: Vec3,
        is_win_objective: bool,
    },
    /// Defender holds a spread defensive perimeter slot around an active defense objective.
    DefendObjective {
        objective_id: String,
        objective_index: usize,
        position: Vec3,
        watch_pos: Vec3,
        is_win_objective: bool,
    },
    /// Bot holds a declarative `.bot.toml` `[[spot]]` tactical position.
    HoldHintSpot {
        spot_name: String,
        kind: BotHintSpotKind,
        position: Vec3,
        aim_dir: Option<Vec3>,
    },
    /// Field Ops or Mortar Soldier calls fire support onto an enemy cluster near an objective.
    FireSupportObjective {
        objective_id: String,
        objective_index: usize,
        target_pos: Vec3,
        weapon: i32,
    },
}

impl EgwObjectiveDirective {
    /// World-space Z-up navigation destination for this directive.
    #[inline]
    #[must_use]
    pub const fn target_pos(&self) -> Vec3 {
        match self {
            Self::BuildObjective { work_pos, .. } | Self::DestroyObjective { work_pos, .. } => {
                *work_pos
            }
            Self::DefuseDynamite { dynamite_pos, .. } => *dynamite_pos,
            Self::EscortEngineer { target_pos, .. }
            | Self::FireSupportObjective { target_pos, .. } => *target_pos,
            Self::AssaultObjective { stand_pos, .. } => *stand_pos,
            Self::DefendObjective { position, .. } | Self::HoldHintSpot { position, .. } => {
                *position
            }
        }
    }

    /// Short diagnostic directive name for `bot_status`.
    #[inline]
    #[must_use]
    pub const fn label_prefix(&self) -> &'static str {
        match self {
            Self::BuildObjective { .. } => "ObjBuild",
            Self::DestroyObjective { .. } => "ObjDestroy",
            Self::DefuseDynamite { .. } => "ObjDefuse",
            Self::EscortEngineer { .. } => "ObjEscort",
            Self::AssaultObjective { .. } => "ObjAssault",
            Self::DefendObjective { .. } => "ObjDefend",
            Self::HoldHintSpot { .. } => "ObjSpot",
            Self::FireSupportObjective { .. } => "ObjFireSup",
        }
    }

    /// Target identifier (objective ID or spot name) for `bot_status` and blackboard keys.
    #[inline]
    #[must_use]
    pub fn target_label(&self) -> &str {
        match self {
            Self::BuildObjective { objective_id, .. }
            | Self::DestroyObjective { objective_id, .. }
            | Self::EscortEngineer { objective_id, .. }
            | Self::AssaultObjective { objective_id, .. }
            | Self::DefendObjective { objective_id, .. }
            | Self::FireSupportObjective { objective_id, .. } => objective_id.as_str(),
            Self::DefuseDynamite { .. } => "dynamite",
            Self::HoldHintSpot { spot_name, .. } => spot_name.as_str(),
        }
    }

    /// `true` when this directive targets an active win objective.
    #[inline]
    #[must_use]
    pub const fn is_win_objective(&self) -> bool {
        match self {
            Self::BuildObjective {
                is_win_objective, ..
            }
            | Self::DestroyObjective {
                is_win_objective, ..
            }
            | Self::EscortEngineer {
                is_win_objective, ..
            }
            | Self::AssaultObjective {
                is_win_objective, ..
            }
            | Self::DefendObjective {
                is_win_objective, ..
            } => *is_win_objective,
            Self::DefuseDynamite { .. } => true,
            Self::HoldHintSpot { .. } | Self::FireSupportObjective { .. } => false,
        }
    }
}

/// Complete strategic assignment for one bot produced by [`EgwObjectiveDirector::plan_team`].
#[derive(Debug, Clone, PartialEq)]
pub struct EgwObjectiveAssignment {
    /// Server client slot.
    pub client_num: i32,
    /// Assigned high-level tactical role.
    pub role: TacticalRole,
    /// Derived team posture at the time of planning.
    pub posture: ObjectiveTeamPosture,
    /// Relative urgency score (`> 0.0`).
    pub priority: f32,
    /// Concrete objective directive.
    pub directive: EgwObjectiveDirective,
}

/// Stateless strategic director fallback for non-territory `.egw` objective maps.
#[derive(Debug, Default, Clone)]
pub struct EgwObjectiveDirector;

struct ActiveObjectiveEval<'a> {
    spec: &'a EgwObjectiveSpec,
    live: &'a BotMapObjective,
    team_can_build: bool,
    team_can_destroy: bool,
    enemy_can_build: bool,
    enemy_can_destroy: bool,
    friendly_dynamite: Option<Vec3>,
    has_enemy_dynamite: bool,
    enemy_count_near: usize,
    enemy_cluster_center: Option<Vec3>,
    attack_score: f32,
    defend_score: f32,
}

#[derive(Debug, Clone)]
struct AssignedSapper {
    client_num: i32,
    origin: Vec3,
    objective_index: usize,
    objective_id: String,
    objective_origin: Vec3,
    perimeter_radius: f32,
    is_win_objective: bool,
    escort_count: usize,
}

impl EgwObjectiveDirector {
    /// Plan coordinated attacker/defender assignments across all classes for every bot in `bots`
    /// belonging to `team` on a non-territory `.egw` objective map.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn plan_team(
        &self,
        map: &EgwObjectiveMap,
        team: BotTeam,
        bots: &[BotStrategicProfile],
        live_objectives: &[BotMapObjective],
        armed_dynamite: &[ArmedDynamite],
        enemy_positions: &[Vec3],
    ) -> Vec<EgwObjectiveAssignment> {
        let Some(enemy_bot_team) = team.opposite() else {
            return Vec::new();
        };
        let entity_team = team.to_entity_team();
        let enemy_entity_team = enemy_bot_team.to_entity_team();
        let team_idx = match team {
            BotTeam::Axis => 0,
            BotTeam::Allies => 1,
            BotTeam::Spectator => return Vec::new(),
        };
        let enemy_idx = 1 - team_idx;

        let mut team_bots: Vec<&BotStrategicProfile> =
            bots.iter().filter(|b| b.team == team).collect();
        if team_bots.is_empty() || !map.has_objectives() {
            return Vec::new();
        }
        team_bots.sort_by_key(|b| b.client_num);

        let posture = map.team_posture(team);
        let matched_live = map.match_live_objectives(live_objectives);

        let mut active: Vec<ActiveObjectiveEval<'_>> = Vec::new();
        for (spec, live_opt) in map.objectives.iter().zip(matched_live) {
            if !spec.enabled {
                continue;
            }
            let Some(live) = live_opt else {
                continue;
            };
            let team_can_build = live.buildable_by == entity_team;
            let team_can_destroy = live.destroyable_by[team_idx];
            let enemy_can_build = live.buildable_by == enemy_entity_team;
            let enemy_can_destroy = live.destroyable_by[enemy_idx];
            if !team_can_build && !team_can_destroy && !enemy_can_build && !enemy_can_destroy {
                continue;
            }

            let dyna_reach = live.radius + 256.0;
            let friendly_dynamite = armed_dynamite
                .iter()
                .find(|d| d.planter_team == team && live.distance_to(d.pos) <= dyna_reach)
                .map(|d| d.pos);
            let has_enemy_dynamite = armed_dynamite
                .iter()
                .any(|d| d.planter_team != team && live.distance_to(d.pos) <= dyna_reach);

            let threat_radius = spec.perimeter_radius + 400.0;
            let threat_radius_sq = threat_radius * threat_radius;
            let mut enemy_sum = Vec3::ZERO;
            let mut enemy_count_near = 0usize;
            for &epos in enemy_positions {
                if epos.is_finite() && epos.distance_squared(spec.origin) <= threat_radius_sq {
                    enemy_sum += epos;
                    enemy_count_near += 1;
                }
            }
            let enemy_cluster_center = (enemy_count_near >= FIRE_SUPPORT_MIN_CLUSTER)
                .then(|| enemy_sum / (enemy_count_near as f32));

            let order_penalty = (spec.order.min(32) as f32) * 8.0;
            let attack_score = if team_can_build || team_can_destroy {
                let mut base = if spec.is_win_objective {
                    let is_primary_completion = (spec.kind == ObjectiveKind::Constructible
                        && team_can_build)
                        || (spec.kind == ObjectiveKind::Destructible && team_can_destroy);
                    if is_primary_completion { 160.0 } else { 150.0 }
                } else {
                    match spec.effect {
                        ObjectiveEffect::Bridge => 88.0,
                        ObjectiveEffect::CommandPost => 78.0,
                        ObjectiveEffect::VehicleDepot => 74.0,
                        ObjectiveEffect::RadarIntel => 70.0,
                        ObjectiveEffect::None => 65.0,
                    }
                };
                if friendly_dynamite.is_some() && team_can_destroy {
                    base *= 0.85;
                }
                (base - order_penalty).max(10.0) * spec.priority_weight
            } else {
                0.0
            };

            let defend_score = if enemy_can_destroy || enemy_can_build {
                let mut base = if spec.is_win_objective { 160.0 } else { 65.0 };
                if has_enemy_dynamite {
                    base += 65.0;
                }
                base += (enemy_count_near.min(6) as f32) * 10.0;
                (base - order_penalty).max(10.0) * spec.priority_weight
            } else {
                0.0
            };

            active.push(ActiveObjectiveEval {
                spec,
                live,
                team_can_build,
                team_can_destroy,
                enemy_can_build,
                enemy_can_destroy,
                friendly_dynamite,
                has_enemy_dynamite,
                enemy_count_near,
                enemy_cluster_center,
                attack_score,
                defend_score,
            });
        }

        if active.is_empty() && armed_dynamite.iter().all(|d| d.planter_team == team) {
            return Vec::new();
        }

        let mut attack_indices: Vec<usize> = active
            .iter()
            .enumerate()
            .filter(|(_, a)| a.team_can_build || a.team_can_destroy)
            .map(|(i, _)| i)
            .collect();
        attack_indices.sort_by(|&a, &b| {
            active[b]
                .attack_score
                .total_cmp(&active[a].attack_score)
                .then_with(|| active[a].spec.order.cmp(&active[b].spec.order))
                .then_with(|| active[a].spec.index.cmp(&active[b].spec.index))
        });

        let mut defend_indices: Vec<usize> = active
            .iter()
            .enumerate()
            .filter(|(_, a)| a.enemy_can_destroy || a.enemy_can_build)
            .map(|(i, _)| i)
            .collect();
        defend_indices.sort_by(|&a, &b| {
            active[b]
                .defend_score
                .total_cmp(&active[a].defend_score)
                .then_with(|| active[a].spec.order.cmp(&active[b].spec.order))
                .then_with(|| active[a].spec.index.cmp(&active[b].spec.index))
        });

        let mut assigned: BTreeMap<i32, EgwObjectiveAssignment> = BTreeMap::new();
        let mut sappers: Vec<AssignedSapper> = Vec::new();

        // 1. Enemy armed dynamite -> highest-priority Engineer defuse interrupt (no 6000u cap).
        let mut hostile_dyna: Vec<&ArmedDynamite> = armed_dynamite
            .iter()
            .filter(|d| d.planter_team != team)
            .collect();
        hostile_dyna.sort_by_key(|d| d.fuse_remaining_ms);
        for dyna in hostile_dyna {
            let best_eng = team_bots
                .iter()
                .filter(|b| !assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer)
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(dyna.pos)
                        .total_cmp(&b.origin.distance_squared(dyna.pos))
                });
            if let Some(bot) = best_eng {
                assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Defend,
                        posture,
                        priority: 220.0,
                        directive: EgwObjectiveDirective::DefuseDynamite {
                            dynamite_pos: dyna.pos,
                            fuse_remaining_ms: dyna.fuse_remaining_ms,
                        },
                    },
                );
            }
        }

        // 2. Assign Engineers to active build/destroy objectives (cross-map, no 6000u blind spot).
        let win_eng_targets: Vec<usize> = attack_indices
            .iter()
            .copied()
            .filter(|&i| {
                let a = &active[i];
                a.spec.is_win_objective && !(a.team_can_destroy && a.friendly_dynamite.is_some())
            })
            .collect();
        let support_eng_targets: Vec<usize> = attack_indices
            .iter()
            .copied()
            .filter(|&i| {
                let a = &active[i];
                !a.spec.is_win_objective && !(a.team_can_destroy && a.friendly_dynamite.is_some())
            })
            .collect();

        let free_engineer_count = team_bots
            .iter()
            .filter(|b| !assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer)
            .count();

        let win_defense_threatened = defend_indices.iter().any(|&i| {
            let a = &active[i];
            a.spec.is_win_objective && (a.has_enemy_dynamite || a.enemy_count_near > 0)
        });

        let assign_engineer_to = |eval_idx: usize,
                                  assigned: &mut BTreeMap<i32, EgwObjectiveAssignment>,
                                  sappers: &mut Vec<AssignedSapper>|
         -> bool {
            let eval = &active[eval_idx];
            let best_eng = team_bots
                .iter()
                .filter(|b| !assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer)
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(eval.spec.origin)
                        .total_cmp(&b.origin.distance_squared(eval.spec.origin))
                });
            let Some(bot) = best_eng else {
                return false;
            };
            let work_pos = eval.live.closest_point(bot.origin);
            let (role, directive) = if eval.team_can_build {
                let role = if eval.spec.is_win_objective
                    && eval.spec.kind == ObjectiveKind::Constructible
                {
                    TacticalRole::Attack
                } else {
                    TacticalRole::EngineerSupport
                };
                (
                    role,
                    EgwObjectiveDirective::BuildObjective {
                        objective_id: eval.spec.id.clone(),
                        objective_index: eval.spec.index,
                        work_pos,
                        is_win_objective: eval.spec.is_win_objective,
                    },
                )
            } else {
                (
                    TacticalRole::Sabotage,
                    EgwObjectiveDirective::DestroyObjective {
                        objective_id: eval.spec.id.clone(),
                        objective_index: eval.spec.index,
                        work_pos,
                        is_win_objective: eval.spec.is_win_objective,
                        satchel_ok: eval.spec.satchel,
                    },
                )
            };
            assigned.insert(
                bot.client_num,
                EgwObjectiveAssignment {
                    client_num: bot.client_num,
                    role,
                    posture,
                    priority: eval.attack_score + 20.0,
                    directive,
                },
            );
            sappers.push(AssignedSapper {
                client_num: bot.client_num,
                origin: bot.origin,
                objective_index: eval.spec.index,
                objective_id: eval.spec.id.clone(),
                objective_origin: eval.spec.origin,
                perimeter_radius: eval.spec.perimeter_radius,
                is_win_objective: eval.spec.is_win_objective,
                escort_count: 0,
            });
            true
        };

        if free_engineer_count > 0 {
            if posture == ObjectiveTeamPosture::Defender {
                // Defenders first rebuild destroyed win objectives / counter-destroy built attacker
                // win objectives, then optionally build defensive supporting objectives if win
                // objectives aren't under immediate attack.
                for &eval_idx in &win_eng_targets {
                    assign_engineer_to(eval_idx, &mut assigned, &mut sappers);
                }
                let remaining_engs = team_bots
                    .iter()
                    .filter(|b| {
                        !assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer
                    })
                    .count();
                let keep_for_defense = usize::from(
                    !defend_indices.is_empty() && (remaining_engs >= 2 || win_defense_threatened),
                );
                let mut support_budget = remaining_engs.saturating_sub(keep_for_defense);
                for &eval_idx in &support_eng_targets {
                    if support_budget == 0 {
                        break;
                    }
                    if assign_engineer_to(eval_idx, &mut assigned, &mut sappers) {
                        support_budget -= 1;
                    }
                }
            } else {
                // Attackers / Balanced: prioritize active win objectives (tackling earliest stage
                // / highest priority first), allocating surplus engineers to supporting objectives
                // when >= 2 engineers are available.
                let min_win_order = win_eng_targets
                    .iter()
                    .map(|&i| active[i].spec.order)
                    .min()
                    .unwrap_or(0);
                let focused_win: Vec<usize> = win_eng_targets
                    .iter()
                    .copied()
                    .filter(|&i| active[i].spec.order == min_win_order)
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
                        if !assign_engineer_to(eval_idx, &mut assigned, &mut sappers) {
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
                        if !assign_engineer_to(eval_idx, &mut assigned, &mut sappers) {
                            break;
                        }
                    }
                }
            }
        }

        // 3. Satchel-capable Covert Ops on satchel-destroyable objectives (max 1 per objective).
        for &eval_idx in &attack_indices {
            let eval = &active[eval_idx];
            if !eval.team_can_destroy || !eval.spec.satchel || eval.friendly_dynamite.is_some() {
                continue;
            }
            let best_cov = team_bots
                .iter()
                .filter(|b| !assigned.contains_key(&b.client_num) && b.class == BotClass::CovertOps)
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(eval.spec.origin)
                        .total_cmp(&b.origin.distance_squared(eval.spec.origin))
                });
            if let Some(bot) = best_cov {
                let work_pos = eval.live.closest_point(bot.origin);
                assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Sabotage,
                        posture,
                        priority: eval.attack_score + 15.0,
                        directive: EgwObjectiveDirective::DestroyObjective {
                            objective_id: eval.spec.id.clone(),
                            objective_index: eval.spec.index,
                            work_pos,
                            is_win_objective: eval.spec.is_win_objective,
                            satchel_ok: true,
                        },
                    },
                );
            }
        }

        // 4. Field Ops / Mortar Soldier fire support on enemy clusters near active objectives.
        let mut cluster_targets: Vec<(f32, usize, Vec3)> = active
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
            let eval = &active[eval_idx];
            let best_support = team_bots
                .iter()
                .filter(|b| {
                    !assigned.contains_key(&b.client_num)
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
                assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::FireSupport,
                        posture,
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

        // 5. Optional `.bot.toml` `[[spot]]` tactical assignments (capped so hint spots never
        //    starve the main objective push / defense perimeter).
        if !map.hint_spots.is_empty() {
            let mut eligible_spots: Vec<&BotHintSpot> = map
                .hint_spots
                .iter()
                .filter(|s| s.team.includes(team))
                .collect();
            eligible_spots.sort_by(|a, b| {
                b.priority
                    .total_cmp(&a.priority)
                    .then_with(|| a.name.cmp(&b.name))
            });
            let max_spot_bots = (team_bots.len() / 3).max(1);
            let mut spot_bots_assigned = 0usize;
            for spot in eligible_spots {
                if spot_bots_assigned >= max_spot_bots {
                    break;
                }
                let spot_cap = spot.max_users.min(max_spot_bots - spot_bots_assigned);
                for _ in 0..spot_cap {
                    let best_bot = team_bots
                        .iter()
                        .filter(|b| {
                            !assigned.contains_key(&b.client_num)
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
                        BotHintSpotKind::Camp
                        | BotHintSpotKind::Snipe
                        | BotHintSpotKind::Defense => {
                            if posture == ObjectiveTeamPosture::Attacker
                                && defend_indices.is_empty()
                            {
                                TacticalRole::Attack
                            } else {
                                TacticalRole::Defend
                            }
                        }
                    };
                    assigned.insert(
                        bot.client_num,
                        EgwObjectiveAssignment {
                            client_num: bot.client_num,
                            role,
                            posture,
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

        // 6. Split remaining bots across Escort / Assault / Defend Perimeter according to team
        //    posture.
        let mut remaining: Vec<&BotStrategicProfile> = team_bots
            .iter()
            .copied()
            .filter(|b| !assigned.contains_key(&b.client_num))
            .collect();
        // Sort Medics first among remaining so Medics naturally take Engineer escort slots before
        // other classes.
        remaining.sort_by_key(|b| (usize::from(b.class != BotClass::Medic), b.client_num));

        let has_attack = !attack_indices.is_empty() || !sappers.is_empty();
        let has_defend = !defend_indices.is_empty();
        let target_attackers = if !has_attack {
            0
        } else if !has_defend {
            remaining.len()
        } else {
            let ratio = match posture {
                ObjectiveTeamPosture::Attacker => {
                    if remaining.len() <= 2 && map.offense_ratio_override.is_none() {
                        1.0
                    } else {
                        map.offense_ratio_override.unwrap_or(0.85)
                    }
                }
                ObjectiveTeamPosture::Defender => {
                    if remaining.len() <= 2 && map.defense_ratio_override.is_none() {
                        0.0
                    } else {
                        1.0 - map.defense_ratio_override.unwrap_or(0.85)
                    }
                }
                ObjectiveTeamPosture::Balanced => map.offense_ratio_override.unwrap_or(0.55),
            };
            ((remaining.len() as f32 * ratio).round() as usize).min(remaining.len())
        };

        let win_attack_indices: Vec<usize> = attack_indices
            .iter()
            .copied()
            .filter(|&i| active[i].spec.is_win_objective)
            .collect();
        let assault_pool = if !win_attack_indices.is_empty() {
            &win_attack_indices
        } else {
            &attack_indices
        };

        let win_defend_indices: Vec<usize> = defend_indices
            .iter()
            .copied()
            .filter(|&i| active[i].spec.is_win_objective)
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

                // Medics (and up to 1 non-medic escort per unescorted win-objective sapper)
                // escort attacking engineers pushing active objectives.
                let wants_escort = !sappers.is_empty()
                    && (bot.class == BotClass::Medic
                        || sappers
                            .iter()
                            .any(|s| s.is_win_objective && s.escort_count == 0));
                if wants_escort
                    && let Some(sapper_idx) = pick_sapper_to_escort(&sappers, bot.origin)
                {
                    let sapper = &mut sappers[sapper_idx];
                    let escort_slot = sapper.escort_count;
                    sapper.escort_count += 1;
                    let target_pos = compute_escort_position(sapper, escort_slot);
                    assigned.insert(
                        bot.client_num,
                        EgwObjectiveAssignment {
                            client_num: bot.client_num,
                            role: TacticalRole::Attack,
                            posture,
                            priority: if sapper.is_win_objective {
                                145.0
                            } else {
                                90.0
                            },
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
                    let eval = &active[eval_idx];
                    let slot_entry = assault_slots.entry(eval.spec.index).or_insert(0);
                    let slot_i = *slot_entry;
                    *slot_entry += 1;
                    let stand_pos = if let Some(dyna_pos) = eval.friendly_dynamite {
                        compute_objective_ring_slot(
                            dyna_pos,
                            DYNAMITE_SAFE_DISTANCE + 80.0,
                            slot_i,
                        )
                    } else {
                        compute_objective_ring_slot(
                            eval.spec.origin,
                            (eval.spec.perimeter_radius * 0.72).max(160.0),
                            slot_i,
                        )
                    };
                    assigned.insert(
                        bot.client_num,
                        EgwObjectiveAssignment {
                            client_num: bot.client_num,
                            role: TacticalRole::Attack,
                            posture,
                            priority: eval.attack_score,
                            directive: EgwObjectiveDirective::AssaultObjective {
                                objective_id: eval.spec.id.clone(),
                                objective_index: eval.spec.index,
                                stand_pos,
                                objective_pos: eval.spec.origin,
                                is_win_objective: eval.spec.is_win_objective,
                            },
                        },
                    );
                    continue;
                }
            }

            if has_defend {
                let defend_pool = if !win_defend_indices.is_empty()
                    && (win_defense_threatened || !(defend_cursor + 1).is_multiple_of(6))
                {
                    &win_defend_indices
                } else {
                    &defend_indices
                };
                let eval_idx = defend_pool[defend_cursor % defend_pool.len()];
                defend_cursor += 1;
                let eval = &active[eval_idx];
                let slot_entry = defend_slots.entry(eval.spec.index).or_insert(0);
                let slot_i = *slot_entry;
                *slot_entry += 1;
                let position = compute_objective_ring_slot(
                    eval.spec.origin,
                    eval.spec.perimeter_radius,
                    slot_i,
                );
                assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Defend,
                        posture,
                        priority: eval.defend_score,
                        directive: EgwObjectiveDirective::DefendObjective {
                            objective_id: eval.spec.id.clone(),
                            objective_index: eval.spec.index,
                            position,
                            watch_pos: eval.spec.origin,
                            is_win_objective: eval.spec.is_win_objective,
                        },
                    },
                );
            }
        }

        assigned.into_values().collect()
    }
}

fn parse_worldspawn_objective_rules(entity_string: &str) -> (Option<BotTeam>, Vec<String>) {
    let tokens = tokenize_entity_string(entity_string);
    let mut defending_team = None;
    let mut win_objectives = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i] != "{" {
            i += 1;
            continue;
        }
        i += 1;
        let mut block: HashMap<String, String> = HashMap::new();
        while i < tokens.len() && tokens[i] != "}" {
            let key = tokens[i].to_ascii_lowercase();
            i += 1;
            if i < tokens.len() && tokens[i] != "}" {
                block.insert(key, tokens[i].clone());
                i += 1;
            }
        }
        i += 1;
        if block
            .get("classname")
            .is_some_and(|c| c.eq_ignore_ascii_case("worldspawn"))
        {
            if let Some(raw_team) = block.get("egw_defending_team") {
                defending_team = parse_bot_team_token(raw_team);
            }
            if let Some(raw_wins) = block.get("egw_win_objectives") {
                win_objectives = raw_wins
                    .split([';', ',', ' ', '\t'])
                    .map(str::trim)
                    .filter(|id| !id.is_empty() && id.len() <= 64)
                    .take(MAX_WIN_OBJECTIVES)
                    .map(str::to_owned)
                    .collect();
            }
            break;
        }
    }
    (defending_team, win_objectives)
}

fn parse_bot_team_token(raw: &str) -> Option<BotTeam> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "axis" | "r" | "red" | "1" => Some(BotTeam::Axis),
        "allies" | "allied" | "b" | "blue" | "2" => Some(BotTeam::Allies),
        _ => None,
    }
}

fn infer_unanimous_attacker<'a>(
    specs: impl Iterator<Item = &'a EgwObjectiveSpec>,
) -> Option<BotTeam> {
    let mut inferred: Option<BotTeam> = None;
    for spec in specs {
        let atk = match (spec.kind, spec.team) {
            (ObjectiveKind::Constructible, ObjectiveTeamRule::Fixed(t)) => {
                match BotTeam::from_entity_team(t) {
                    BotTeam::Axis => Some(BotTeam::Axis),
                    BotTeam::Allies => Some(BotTeam::Allies),
                    BotTeam::Spectator => None,
                }
            }
            (ObjectiveKind::Destructible, ObjectiveTeamRule::Fixed(t)) => {
                BotTeam::from_entity_team(t).opposite()
            }
            (_, ObjectiveTeamRule::RegionOwner) => None,
        };
        let Some(team) = atk else {
            continue;
        };
        if let Some(prev) = inferred {
            if prev != team {
                return None;
            }
        } else {
            inferred = Some(team);
        }
    }
    inferred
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
