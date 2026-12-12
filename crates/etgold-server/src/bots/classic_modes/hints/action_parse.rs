use super::parser::PartialTriggerOrStage;
use super::toml_prim::{
    parse_toml_bool, parse_toml_f32, parse_toml_string, parse_toml_string_array_bounded,
    parse_toml_vec3,
};
use super::{
    MAX_ACTIONS_PER_TRIGGER, NavGateTargetSpec, SpawnTargetSpec, TriggerAction, TriggerEntityState,
    TriggerEventKind,
};
use crate::bots::classic_modes::roles::{BotRoleMask, RoleQuota};
use crate::bots::classic_modes::types::GoalTeamMask;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::{BotTeam, DynamicGateKind};

pub(super) fn parse_trigger_or_stage_kv(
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
                let kind = TriggerEventKind::parse(ev_part)
                    .ok_or_else(|| format!("line {line_no}: invalid trigger event '{ev_part}'"))?;
                target.on_event = Some(kind);
                let clean = target_part.trim();
                if !clean.is_empty() {
                    target.event_target = Some(clean.to_owned());
                }
            } else {
                let kind = TriggerEventKind::parse(&raw)
                    .ok_or_else(|| format!("line {line_no}: invalid trigger event '{raw}'"))?;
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
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 160)?;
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
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 160)?;
            for pattern in items {
                target.push_action(TriggerAction::SetGoalAvailable {
                    team,
                    available,
                    pattern,
                });
            }
        }
        "set_priority" => {
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 160)?;
            for item in items {
                let action = parse_priority_action(&item, line_no)?;
                target.push_action(action);
            }
        }
        "enable_routes" | "disable_routes" => {
            let enabled = key == "enable_routes";
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 128)?;
            for route_node in items {
                target.push_action(TriggerAction::SetRouteNodeEnabled {
                    route_node,
                    enabled,
                });
            }
        }
        "set_route_weight" => {
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 160)?;
            for item in items {
                let action = parse_route_weight_action(&item, line_no)?;
                target.push_action(action);
            }
        }
        "nav_gate" => {
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 160)?;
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
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 160)?;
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
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 160)?;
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
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 128)?;
            for item in items {
                let action = parse_set_spawn_action(&item, line_no)?;
                target.push_action(action);
            }
        }
        "min_class" | "max_class" => {
            let is_min = key == "min_class";
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 128)?;
            for item in items {
                let action = parse_class_quota_action(&item, is_min, line_no)?;
                target.push_action(action);
            }
        }
        "set_max_users" => {
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 128)?;
            for item in items {
                let Some((pat, cnt_str)) = item.split_once('=') else {
                    return Err(format!(
                        "line {line_no}: expected 'pattern=count' in set_max_users"
                    ));
                };
                let count = cnt_str
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("line {line_no}: invalid max_users '{cnt_str}'"))?;
                target.push_action(TriggerAction::SetMaxUsers {
                    pattern: pat.trim().to_owned(),
                    count,
                });
            }
        }
        "limit_class" => {
            let items =
                parse_toml_string_array_bounded(val, line_no, MAX_ACTIONS_PER_TRIGGER, 160)?;
            for item in items {
                let action = parse_limit_class_action(&item, line_no)?;
                target.push_action(action);
            }
        }
        _ => {}
    }
    Ok(())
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
