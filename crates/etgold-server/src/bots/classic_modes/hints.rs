use glam::Vec3;

use super::types::{BotHintSpotKind, ClassicGoal, ClassicGoalKind, ClassicMapGoals, GoalTeamMask};
use crate::bots::lifecycle::BotClass;
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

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

/// Lightweight declarative `.bot.toml` hints augmenting zero-script entity auto-discovery.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClassicBotHints {
    pub spots: Vec<BotHintSpot>,
}

impl ClassicBotHints {
    /// Parse a lightweight `.bot.toml` declarative hint document containing `[[spot]]` blocks.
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
    pub fn parse_toml(input: &str) -> Result<Self, String> {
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

        fn flush_spot(
            current: &mut Option<PartialSpot>,
            out: &mut Vec<BotHintSpot>,
            line_no: usize,
        ) -> Result<(), String> {
            let Some(p) = current.take() else {
                return Ok(());
            };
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

        let mut spots = Vec::new();
        let mut current: Option<PartialSpot> = None;
        let mut in_spot_section = false;

        for (idx, raw_line) in input.lines().enumerate() {
            let line_no = idx + 1;
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("[[") && line.ends_with("]]") {
                flush_spot(&mut current, &mut spots, line_no)?;
                let section = line[2..line.len() - 2].trim().to_ascii_lowercase();
                if section == "spot" {
                    current = Some(PartialSpot::default());
                    in_spot_section = true;
                } else {
                    in_spot_section = false;
                }
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                flush_spot(&mut current, &mut spots, line_no)?;
                in_spot_section = false;
                continue;
            }
            if !in_spot_section {
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                return Err(format!("line {line_no}: expected 'key = value'"));
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();
            let Some(spot) = current.as_mut() else {
                continue;
            };
            match key.as_str() {
                "name" => spot.name = Some(parse_toml_string(val, line_no)?),
                "kind" => {
                    let s = parse_toml_string(val, line_no)?;
                    spot.kind = Some(
                        BotHintSpotKind::parse(&s)
                            .ok_or_else(|| format!("line {line_no}: invalid spot kind '{s}'"))?,
                    );
                }
                "team" => {
                    let s = parse_toml_string(val, line_no)?;
                    spot.team = Some(
                        GoalTeamMask::parse(&s)
                            .ok_or_else(|| format!("line {line_no}: invalid team '{s}'"))?,
                    );
                }
                "class" => {
                    let s = parse_toml_string(val, line_no)?;
                    spot.class = Some(
                        BotClass::parse(&s)
                            .ok_or_else(|| format!("line {line_no}: invalid class '{s}'"))?,
                    );
                }
                "pos" => spot.pos = Some(parse_toml_vec3(val, line_no)?),
                "aim" => spot.aim = Some(parse_toml_vec3(val, line_no)?),
                "priority" => {
                    let p = val
                        .parse::<f32>()
                        .map_err(|_| format!("line {line_no}: invalid float '{val}'"))?;
                    if !p.is_finite() {
                        return Err(format!("line {line_no}: non-finite priority"));
                    }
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
        flush_spot(&mut current, &mut spots, input.lines().count())?;
        Ok(Self { spots })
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
