//! Static `.egw` objective-map metadata, `worldspawn` rule parsing, `.bot.toml` hint application,
//! and live objective matching.

use std::collections::{HashMap, HashSet, VecDeque};

use super::{EgwObjectiveSpec, ObjectiveTeamPosture};
use crate::bots::classic_modes::{BotHintSpot, ClassicBotHints, DefendingTeamOverride};
use crate::bots::path::BotTeam;
use crate::objectives::{BotMapObjective, MapObjectives, ObjectiveKind, ObjectiveTeamRule};
use crate::world::tokenize_entity_string;

/// Maximum `egw_win_objectives` IDs parsed from `worldspawn` (matching `vehicles/host/round.rs`).
const MAX_WIN_OBJECTIVES: usize = 64;

/// Maximum `.bot.toml` tactical spots retained on an [`EgwObjectiveMap`].
const MAX_STORED_HINT_SPOTS: usize = 256;

/// Order base for transitive `requires_objectives` prerequisites of win objectives so earlier-stage
/// breach objectives always sort ahead of optional side objectives (`NON_WIN_ORDER_BASE`).
const STAGE_PREREQ_ORDER_BASE: usize = 100;

/// Default sentinel `order` base for non-win objectives so win objectives always sort first unless
/// overridden via `.bot.toml`.
const NON_WIN_ORDER_BASE: usize = 10_000;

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
        let stage_prereqs = collect_win_prerequisites(&parsed, &win_objectives);
        let objectives = parsed
            .objectives()
            .iter()
            .enumerate()
            .map(|(index, obj)| {
                let win_pos = win_objectives
                    .iter()
                    .position(|w| w.eq_ignore_ascii_case(&obj.def.id));
                let is_stage_prerequisite =
                    win_pos.is_none() && stage_prereqs.contains(&obj.def.id.to_ascii_lowercase());
                let perimeter_radius = (obj.def.radius + 200.0).clamp(240.0, 560.0);
                let order = if let Some(pos) = win_pos {
                    pos
                } else if is_stage_prerequisite {
                    STAGE_PREREQ_ORDER_BASE + index
                } else {
                    NON_WIN_ORDER_BASE + index
                };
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
                    is_stage_prerequisite,
                    order,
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

    /// Returns `true` if `id` is listed in `egw_win_objectives` (case-insensitive).
    #[must_use]
    pub fn is_win_id(&self, id: &str) -> bool {
        self.win_objectives
            .iter()
            .any(|w| w.eq_ignore_ascii_case(id))
    }

    /// Returns `true` if `live` corresponds to an enabled win objective or mandatory earlier-stage
    /// prerequisite on this map.
    #[must_use]
    pub fn is_live_win_objective(&self, live: &BotMapObjective) -> bool {
        self.objectives.iter().any(|spec| {
            spec.enabled && spec.is_primary() && live.pos.distance_squared(spec.origin) <= 16.0
        })
    }
}

/// Transitively collect lowercase `requires_objectives` IDs needed to unlock any entry in
/// `win_objectives` (walking `egw_objective`, `egw_dropoff_zone`, and `egw_carryable` chains).
fn collect_win_prerequisites(parsed: &MapObjectives, win_objectives: &[String]) -> HashSet<String> {
    let mut deps_by_id: HashMap<String, Vec<String>> = HashMap::new();
    for obj in parsed.objectives() {
        deps_by_id
            .entry(obj.def.id.to_ascii_lowercase())
            .or_default()
            .extend(
                obj.def
                    .requires_objectives
                    .iter()
                    .map(|r| r.to_ascii_lowercase()),
            );
    }
    for zone in parsed.dropoff_zones() {
        let entry = deps_by_id
            .entry(zone.def.id.to_ascii_lowercase())
            .or_default();
        entry.extend(
            zone.def
                .requires_objectives
                .iter()
                .map(|r| r.to_ascii_lowercase()),
        );
        // Any carryable feeding a win dropoff zone also contributes its prerequisites.
        for carry in parsed.carryables() {
            if carry
                .def
                .carryable_id
                .eq_ignore_ascii_case(&zone.def.carryable_id)
                || carry.def.id.eq_ignore_ascii_case(&zone.def.carryable_id)
            {
                entry.extend(
                    carry
                        .def
                        .requires_objectives
                        .iter()
                        .map(|r| r.to_ascii_lowercase()),
                );
            }
        }
    }
    for carry in parsed.carryables() {
        deps_by_id
            .entry(carry.def.id.to_ascii_lowercase())
            .or_default()
            .extend(
                carry
                    .def
                    .requires_objectives
                    .iter()
                    .map(|r| r.to_ascii_lowercase()),
            );
    }

    let mut prereqs = HashSet::new();
    let mut queue: VecDeque<String> = win_objectives
        .iter()
        .map(|w| w.to_ascii_lowercase())
        .collect();
    let mut visited: HashSet<String> = queue.iter().cloned().collect();
    while let Some(id) = queue.pop_front() {
        if let Some(reqs) = deps_by_id.get(&id) {
            for req in reqs {
                prereqs.insert(req.clone());
                if visited.insert(req.clone()) {
                    queue.push_back(req.clone());
                }
            }
        }
    }
    prereqs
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
