use glam::Vec3;

use super::action_parse::parse_trigger_or_stage_kv;
use super::toml_prim::{
    parse_toml_bool, parse_toml_f32, parse_toml_string, parse_toml_string_array_bounded,
    parse_toml_vec3, strip_toml_comment,
};
use super::{
    BotHintSpot, ClassicBotHints, DefendingTeamOverride, MAX_ACTIONS_PER_TRIGGER, MAX_HINT_SPOTS,
    MAX_HINT_STAGES, MAX_HINT_TRIGGERS, MAX_HINT_WIN_OBJECTIVES, MAX_OBJECTIVE_OVERRIDES,
    NavGateTargetSpec, ObjectiveHintOverride, ObjectiveMapHints, StageHintRule, TriggerAction,
    TriggerEntityState, TriggerEventKind, TriggerHintRule, TriggerMatcher,
};
use crate::bots::classic_modes::types::{BotHintSpotKind, GoalTeamMask};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::{BotTeam, DynamicGateKind};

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
pub(super) struct PartialTriggerOrStage {
    pub(super) name: Option<String>,
    pub(super) stage_index: Option<u32>,
    pub(super) once: bool,
    pub(super) delay_ms: u32,
    pub(super) on_map_load: bool,
    pub(super) on_announce: Option<String>,
    pub(super) on_event: Option<TriggerEventKind>,
    pub(super) event_target: Option<String>,
    pub(super) event_team: Option<BotTeam>,
    pub(super) on_entity_state: Option<(String, TriggerEntityState)>,
    pub(super) entity_name: Option<String>,
    pub(super) entity_state: Option<TriggerEntityState>,
    pub(super) region_mins: Option<Vec3>,
    pub(super) region_maxs: Option<Vec3>,
    pub(super) region_exit: bool,
    pub(super) region_team: Option<GoalTeamMask>,
    pub(super) region_entity: Option<String>,
    pub(super) on_stage: Option<u32>,
    pub(super) nav_gate_mins: Option<Vec3>,
    pub(super) nav_gate_maxs: Option<Vec3>,
    pub(super) nav_gate_state: Option<DynamicGateKind>,
    pub(super) actions: Vec<TriggerAction>,
}

impl PartialTriggerOrStage {
    pub(super) fn push_action(&mut self, action: TriggerAction) {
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

impl ClassicBotHints {
    /// Parse a `.bot.toml` declarative hint document containing optional `[[spot]]`,
    /// `[objectives]`, `[[objective]]`, and v2 `[[stage]]` / `[[trigger]]` blocks.
    ///
    /// Fully backwards-compatible with existing `.bot.toml` v1 files.
    pub fn parse_toml(input: &str) -> Result<Self, String> {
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
