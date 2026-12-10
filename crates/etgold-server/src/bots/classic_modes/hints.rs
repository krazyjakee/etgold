use glam::Vec3;

use super::types::{
    BotHintSpotKind, ClassicGoal, ClassicGoalKind, ClassicMapGoals, GoalProperties, GoalTeamMask,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

/// Maximum tactical `[[spot]]` entries accepted from one `.bot.toml` file.
const MAX_HINT_SPOTS: usize = 256;

/// Maximum per-objective `[[objective]]` override entries accepted from one `.bot.toml` file.
const MAX_OBJECTIVE_OVERRIDES: usize = 64;

/// Maximum win-objective IDs accepted in `[objectives] win_objectives = [...]`.
const MAX_HINT_WIN_OBJECTIVES: usize = 64;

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

/// Lightweight declarative `.bot.toml` hints augmenting zero-script entity auto-discovery and
/// non-territory `.egw` objective maps.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClassicBotHints {
    pub spots: Vec<BotHintSpot>,
    pub objectives: ObjectiveMapHints,
}

impl ClassicBotHints {
    /// Parse a lightweight `.bot.toml` declarative hint document containing optional `[[spot]]`,
    /// `[objectives]`, and `[[objective]]` blocks.
    ///
    /// Supported keys per `[[spot]]`:
    /// - `name = "hill_snipe"`
    /// - `kind = "camp" | "snipe" | "mortar" | "airstrike" | "defense"`
    /// - `team = "axis" | "allies" | "both"`
    /// - `pos = [x, y, z]`
    /// - `aim = [x, y, z]` (optional)
    /// - `class = "soldier" | "medic" | "engineer" | "fieldops" | "covertops"` (optional)
    /// - `priority = 0.75` (optional, clamped `0.1..=1.5`)
    /// - `max_users = 1` (optional, clamped `1..=8`)
    ///
    /// Supported keys under `[objectives]`:
    /// - `defending_team = "axis" | "allies" | "none"`
    /// - `attacking_team = "axis" | "allies"` (shorthand inverting `defending_team`)
    /// - `win_objectives = ["id_a", "id_b"]`
    /// - `offense_ratio = 0.85` (clamped `0.2..=1.0`)
    /// - `defense_ratio = 0.85` (clamped `0.2..=1.0`)
    ///
    /// Supported keys per `[[objective]]`:
    /// - `id = "radar_dish"`
    /// - `priority = 1.5` (optional, clamped `0.1..=5.0`)
    /// - `win = true` (optional; aliases `is_win`, `win_objective`)
    /// - `order = 0` (optional)
    /// - `perimeter_radius = 420.0` (optional, clamped `96.0..=2048.0`)
    /// - `enabled = true` (optional)
    pub fn parse_toml(input: &str) -> Result<Self, String> {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum HintSection {
            None,
            Spot,
            Objectives,
            ObjectiveOverride,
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

        let mut spots = Vec::new();
        let mut objectives = ObjectiveMapHints::default();
        let mut current_spot: Option<PartialSpot> = None;
        let mut current_obj: Option<PartialObjectiveOverride> = None;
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
                    _ => section = HintSection::None,
                }
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                flush_spot(&mut current_spot, &mut spots, line_no)?;
                flush_objective(&mut current_obj, &mut objectives.overrides, line_no)?;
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
                        objectives.win_objectives = Some(parse_toml_string_array(val, line_no)?);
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
                HintSection::None => {}
            }
        }
        let end_line = input.lines().count();
        flush_spot(&mut current_spot, &mut spots, end_line)?;
        flush_objective(&mut current_obj, &mut objectives.overrides, end_line)?;
        Ok(Self { spots, objectives })
    }
}

impl ClassicMapGoals {
    /// Augment auto-discovered BSP goals with optional `.bot.toml` declarative hints without
    /// modifying or breaking existing auto-discovered goals.
    pub fn apply_hints(&mut self, hints: &ClassicBotHints) {
        for (idx, spot) in hints.spots.iter().enumerate() {
            let id = blackboard_goal_id(&format!("hint:{idx}:{}", spot.name));
            self.roam_anchors.push(spot.pos);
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

fn parse_toml_string_array(val: &str, line_no: usize) -> Result<Vec<String>, String> {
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
    for raw_item in inner.split(',') {
        let item = raw_item.trim();
        if item.is_empty() {
            continue;
        }
        let s = parse_toml_string(item, line_no)?;
        let clean = s.trim();
        if !clean.is_empty() && clean.len() <= 64 && out.len() < MAX_HINT_WIN_OBJECTIVES {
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
