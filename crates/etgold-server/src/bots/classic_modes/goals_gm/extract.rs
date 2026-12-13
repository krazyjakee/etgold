use std::collections::BTreeMap;

use etgold_bsp::EGW_HARD_COORD_BOUND;
use etgold_nav::goals_gm::{GmTable, GmValue};
use glam::Vec3;

use super::{
    GmGoalEntry, GmRouteBranchDef, MAX_GM_AIM_VECTORS, MAX_GM_GOALS, OmniBotGoalType,
    ParsedGoalsGm, secs_to_ms,
};
use crate::bots::classic_modes::roles::{BotRoleMask, DEFAULT_ROLE_PRIORITY_BONUS};
use crate::bots::classic_modes::routes::{MAX_ROUTE_BRANCHES_PER_NODE, MAX_ROUTE_NODES, RouteNode};
use crate::bots::classic_modes::types::{
    DEFAULT_GOAL_RADIUS, GoalStance, GoalTeamMask, MAX_GOAL_USE_POINTS,
};

pub(super) fn extract_top_level_table(table: &GmTable, out: &mut ParsedGoalsGm) {
    if let Some(GmValue::String(name)) = table.get_ci("MapName") {
        out.map_name = Some(name.clone());
    }
    for (key, val) in &table.named {
        let GmValue::Table(sub) = val else {
            continue;
        };
        if key.eq_ignore_ascii_case("MapRoutes") {
            extract_map_routes_table(sub, &mut out.map_routes);
            continue;
        }
        let goal_type = sub
            .get_ci("GoalType")
            .and_then(GmValue::as_str)
            .and_then(OmniBotGoalType::parse_type_or_prefix)
            .or_else(|| OmniBotGoalType::parse_type_or_prefix(key));
        let Some(goal_type) = goal_type else {
            continue;
        };
        let Some(position) = sub.get_ci("Position").and_then(GmValue::as_vec3) else {
            continue;
        };
        if !is_valid_coord_vec3(position) {
            continue;
        }
        let radius = sub
            .get_ci("Radius")
            .and_then(GmValue::as_f32)
            .filter(|r| r.is_finite() && *r > 0.0)
            .unwrap_or(DEFAULT_GOAL_RADIUS);

        if goal_type == OmniBotGoalType::Route {
            if out.routes.len() < MAX_ROUTE_NODES {
                out.routes
                    .push(RouteNode::new(key.clone(), position).with_radius(radius));
            }
            continue;
        }

        if out.goals.len() >= MAX_GM_GOALS {
            continue;
        }

        let tag_name = sub
            .get_ci("TagName")
            .and_then(GmValue::as_str)
            .map(str::to_owned);
        let group_name = sub
            .get_ci("GroupName")
            .and_then(GmValue::as_str)
            .map(str::to_owned);
        let aim_vectors = sub
            .get_ci("AimVectors")
            .map(extract_normalized_vec3_list)
            .unwrap_or_default();
        let use_points = sub
            .get_ci("UsePoints")
            .map(|v| extract_vec3_list(v, MAX_GOAL_USE_POINTS))
            .unwrap_or_default();
        let stance = sub
            .get_ci("Stance")
            .and_then(GmValue::as_str)
            .and_then(GoalStance::parse)
            .unwrap_or(GoalStance::Stand);
        let min_camp_time_s = sub
            .get_ci("MinCampTime")
            .and_then(GmValue::as_f32)
            .unwrap_or(0.0);
        let max_camp_time_s = sub
            .get_ci("MaxCampTime")
            .and_then(GmValue::as_f32)
            .unwrap_or(0.0);
        let role_priority_bonus = sub
            .get_ci("RolePriorityBonus")
            .and_then(GmValue::as_f32)
            .unwrap_or(DEFAULT_ROLE_PRIORITY_BONUS);
        let role_mask = sub
            .get_ci("Roles")
            .or_else(|| sub.get_ci("Role"))
            .map(extract_role_mask)
            .unwrap_or(BotRoleMask::NONE);
        let team_mask = sub
            .get_ci("Team")
            .or_else(|| sub.get_ci("Teams"))
            .and_then(extract_team_mask)
            .or_else(|| {
                // TeamAvailability is a bit mask (1 << team), unlike Team.
                match sub.get_ci("TeamAvailability").and_then(GmValue::as_f32)? as u32 & 6 {
                    2 => Some(GoalTeamMask::AxisOnly),
                    4 => Some(GoalTeamMask::AlliesOnly),
                    6 => Some(GoalTeamMask::Both),
                    _ => None,
                }
            })
            .unwrap_or_else(|| infer_team_from_name(key, group_name.as_deref()));
        let priority = sub.get_ci("Priority").and_then(GmValue::as_f32);
        let max_users = sub
            .get_ci("MaxUsers")
            .and_then(GmValue::as_f32)
            .map(|v| v.round().clamp(1.0, 16.0) as usize);
        let enabled = sub
            .get_ci("Disabled")
            .and_then(GmValue::as_bool)
            .is_none_or(|disabled| !disabled)
            && sub
                .get_ci("Enabled")
                .and_then(GmValue::as_bool)
                .unwrap_or(true);
        let target_pos = sub
            .get_ci("Target")
            .or_else(|| sub.get_ci("TargetPosition"))
            .and_then(GmValue::as_vec3)
            .filter(|&v| is_valid_coord_vec3(v));
        let target_name = sub
            .get_ci("TargetName")
            .or_else(|| sub.get_ci("EntityName"))
            .and_then(GmValue::as_str)
            .map(str::to_owned);
        let prime_ms = sub
            .get_ci("PrimeGrenade")
            .and_then(GmValue::as_f32)
            .map_or(0, secs_to_ms);
        let board_pos = sub
            .get_ci("BoardPosition")
            .and_then(GmValue::as_vec3)
            .filter(|&v| is_valid_coord_vec3(v));
        let exit_pos = sub
            .get_ci("ExitPosition")
            .and_then(GmValue::as_vec3)
            .filter(|&v| is_valid_coord_vec3(v));
        let patrol_waypoints = sub
            .get_ci("Waypoints")
            .or_else(|| sub.get_ci("PatrolPoints"))
            .map(|v| extract_vec3_list(v, 32))
            .unwrap_or_default();
        let max_mines = sub
            .get_ci("MaxMines")
            .and_then(GmValue::as_f32)
            .map_or(3, |v| v.round().clamp(1.0, 10.0) as u32);

        out.goals.push(GmGoalEntry {
            name: key.clone(),
            goal_type,
            tag_name,
            group_name,
            position,
            radius,
            aim_vectors,
            use_points,
            stance,
            min_camp_time_s,
            max_camp_time_s,
            role_mask,
            role_priority_bonus,
            team_mask,
            priority,
            max_users,
            enabled,
            target_pos,
            target_name,
            prime_ms,
            board_pos,
            exit_pos,
            patrol_waypoints,
            max_mines,
        });
    }
}

pub(super) fn extract_map_routes_table(
    table: &GmTable,
    out: &mut BTreeMap<String, Vec<GmRouteBranchDef>>,
) {
    for (goal_name, val) in &table.named {
        let GmValue::Table(route_tbl) = val else {
            continue;
        };
        let branches = extract_route_branches(route_tbl, 0);
        if !branches.is_empty() {
            out.insert(goal_name.clone(), branches);
        }
    }
}

fn extract_route_branches(table: &GmTable, depth: usize) -> Vec<GmRouteBranchDef> {
    if depth >= 8 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (key, val) in &table.named {
        if key.eq_ignore_ascii_case("Weight") {
            continue;
        }
        if out.len() >= MAX_ROUTE_BRANCHES_PER_NODE {
            break;
        }
        if let GmValue::Table(sub) = val {
            let weight = sub
                .get_ci("Weight")
                .and_then(GmValue::as_f32)
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(1.0);
            let children = extract_route_branches(sub, depth + 1);
            out.push(GmRouteBranchDef {
                node_name: key.clone(),
                weight,
                children,
            });
        }
    }
    out
}

fn extract_vec3_list(val: &GmValue, max_items: usize) -> Vec<Vec3> {
    let mut out = Vec::new();
    match val {
        GmValue::Vec3(v) if is_valid_coord_vec3(*v) => out.push(*v),
        GmValue::Table(tbl) => {
            for item in tbl.all_values() {
                if out.len() >= max_items {
                    break;
                }
                if let Some(v) = item.as_vec3()
                    && is_valid_coord_vec3(v)
                {
                    out.push(v);
                }
            }
        }
        _ => {}
    }
    out
}

fn extract_normalized_vec3_list(val: &GmValue) -> Vec<Vec3> {
    extract_vec3_list(val, MAX_GM_AIM_VECTORS)
        .into_iter()
        .filter(|v| v.length_squared() > 1e-6)
        .map(Vec3::normalize)
        .collect()
}

fn extract_role_mask(val: &GmValue) -> BotRoleMask {
    let mut mask = BotRoleMask::NONE;
    match val {
        GmValue::Ident(s) | GmValue::String(s) => {
            if let Some(r) = BotRoleMask::parse(s) {
                mask |= r;
            }
        }
        GmValue::Table(tbl) => {
            for item in tbl.all_values() {
                if let Some(s) = item.as_str()
                    && let Some(r) = BotRoleMask::parse(s)
                {
                    mask |= r;
                }
            }
        }
        _ => {}
    }
    mask
}

fn extract_team_mask(val: &GmValue) -> Option<GoalTeamMask> {
    let parse_one = |v: &GmValue| -> Option<(bool, bool)> {
        match v {
            GmValue::Number(n) => {
                let i = n.round() as i32;
                match i {
                    1 => Some((true, false)),
                    2 => Some((false, true)),
                    _ => None,
                }
            }
            GmValue::Ident(s) | GmValue::String(s) => {
                let lower = s.trim().to_ascii_lowercase();
                let clean = lower.strip_prefix("team.").unwrap_or(&lower);
                match clean {
                    "axis" | "1" | "r" | "red" => Some((true, false)),
                    "allies" | "allied" | "2" | "b" | "blue" => Some((false, true)),
                    "both" | "all" => Some((true, true)),
                    _ => None,
                }
            }
            _ => None,
        }
    };

    match val {
        GmValue::Table(tbl) => {
            let mut axis = false;
            let mut allies = false;
            for item in tbl.all_values() {
                if let Some((ax, al)) = parse_one(item) {
                    axis |= ax;
                    allies |= al;
                }
            }
            match (axis, allies) {
                (true, true) => Some(GoalTeamMask::Both),
                (true, false) => Some(GoalTeamMask::AxisOnly),
                (false, true) => Some(GoalTeamMask::AlliesOnly),
                (false, false) => None,
            }
        }
        other => match parse_one(other)? {
            (true, true) => Some(GoalTeamMask::Both),
            (true, false) => Some(GoalTeamMask::AxisOnly),
            (false, true) => Some(GoalTeamMask::AlliesOnly),
            (false, false) => None,
        },
    }
}

fn infer_team_from_name(name: &str, group: Option<&str>) -> GoalTeamMask {
    let check = |s: &str| -> Option<GoalTeamMask> {
        let lower = s.to_ascii_lowercase();
        let has_axis = lower.contains("axis");
        let has_allies = lower.contains("allies") || lower.contains("allied");
        match (has_axis, has_allies) {
            (true, false) => Some(GoalTeamMask::AxisOnly),
            (false, true) => Some(GoalTeamMask::AlliesOnly),
            _ => None,
        }
    };
    check(name)
        .or_else(|| group.and_then(check))
        .unwrap_or(GoalTeamMask::Both)
}

fn is_valid_coord_vec3(v: Vec3) -> bool {
    v.is_finite()
        && v.x.abs() <= EGW_HARD_COORD_BOUND
        && v.y.abs() <= EGW_HARD_COORD_BOUND
        && v.z.abs() <= EGW_HARD_COORD_BOUND
}
