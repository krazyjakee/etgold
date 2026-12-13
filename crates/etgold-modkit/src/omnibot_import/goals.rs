//! Extract spots and routes from parsed GameMonkey `_goals.gm` tables for `.bot.toml` export.

use etgold_bsp::EGW_HARD_COORD_BOUND;
use etgold_nav::goals_gm::{GmTable, GmValue, parse_top_level_tables};
use glam::Vec3;

use super::{MAX_EXPORT_ROUTES, MAX_EXPORT_SPOTS};
use crate::ModkitError;

#[derive(Default)]
pub(super) struct ParsedGmToml {
    pub(super) map_name: Option<String>,
    pub(super) spots: Vec<ImportedSpot>,
    pub(super) routes: Vec<ImportedRoute>,
}

pub(super) struct ImportedSpot {
    pub(super) name: String,
    pub(super) goal_type: &'static str,
    pub(super) hint_kind: &'static str,
    pub(super) team: &'static str,
    pub(super) class: Option<&'static str>,
    pub(super) pos: Vec3,
    pub(super) aim: Option<Vec3>,
    pub(super) priority: f32,
    pub(super) max_users: usize,
    pub(super) tag_name: Option<String>,
    pub(super) stance: Option<&'static str>,
    pub(super) radius: Option<f32>,
    pub(super) min_camp_time_s: f32,
    pub(super) max_camp_time_s: f32,
    pub(super) role_priority_bonus: Option<f32>,
}

pub(super) struct ImportedRoute {
    pub(super) name: String,
    pub(super) pos: Vec3,
    pub(super) radius: f32,
}

pub(super) fn parse_gm_for_toml(input: &str) -> Result<ParsedGmToml, ModkitError> {
    let tables = parse_top_level_tables(input).map_err(|e| ModkitError::Content(e.to_string()))?;
    let mut out = ParsedGmToml::default();
    for top in &tables {
        collect_gm_tbl(&top.table, &mut out);
    }
    Ok(out)
}

fn collect_gm_tbl(tbl: &GmTable, out: &mut ParsedGmToml) {
    if let Some(GmValue::String(m)) = tbl.get_ci("MapName") {
        out.map_name = Some(m.clone());
    }
    for (key, val) in &tbl.named {
        let GmValue::Table(sub) = val else {
            continue;
        };
        let raw_type = sub
            .get_ci("GoalType")
            .and_then(GmValue::as_str)
            .unwrap_or(key.as_str());
        let Some((goal_type, hint_kind, default_class, default_prio)) =
            classify_gm_goal_for_toml(raw_type)
        else {
            continue;
        };
        let Some(pos) = sub.get_ci("Position").and_then(GmValue::as_vec3) else {
            continue;
        };
        if !pos.is_finite()
            || pos.x.abs() > EGW_HARD_COORD_BOUND
            || pos.y.abs() > EGW_HARD_COORD_BOUND
            || pos.z.abs() > EGW_HARD_COORD_BOUND
        {
            continue;
        }
        let radius = sub
            .get_ci("Radius")
            .and_then(GmValue::as_f32)
            .filter(|r| r.is_finite() && *r > 0.0)
            .map(|r| r.clamp(8.0, 1_024.0));

        if goal_type == "ROUTE" {
            if out.routes.len() < MAX_EXPORT_ROUTES {
                out.routes.push(ImportedRoute {
                    name: key.clone(),
                    pos,
                    radius: radius.unwrap_or(64.0),
                });
            }
            continue;
        }
        if out.spots.len() >= MAX_EXPORT_SPOTS {
            continue;
        }

        let aim = sub.get_ci("AimVectors").and_then(|v| match v {
            GmValue::Vec3(vec) if vec.is_finite() && vec.length_squared() > 1e-6 => {
                Some(vec.normalize())
            }
            GmValue::Table(t) => t
                .all_values()
                .find_map(GmValue::as_vec3)
                .filter(|vec| vec.is_finite() && vec.length_squared() > 1e-6)
                .map(Vec3::normalize),
            _ => None,
        });
        let team = infer_toml_team(key, sub.get_ci("Team").or_else(|| sub.get_ci("Teams")));
        let priority = sub
            .get_ci("Priority")
            .and_then(GmValue::as_f32)
            .unwrap_or(default_prio)
            .clamp(0.1, 1.5);
        let max_users = sub
            .get_ci("MaxUsers")
            .and_then(GmValue::as_f32)
            .map_or(1, |v| v.round().clamp(1.0, 8.0) as usize);
        let tag_name = sub
            .get_ci("TagName")
            .and_then(GmValue::as_str)
            .map(str::to_owned);
        let stance = sub
            .get_ci("Stance")
            .and_then(GmValue::as_str)
            .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                "stand" | "standing" => Some("stand"),
                "crouch" | "crouched" => Some("crouch"),
                "prone" | "lying" => Some("prone"),
                _ => None,
            });
        let min_camp_time_s = sub
            .get_ci("MinCampTime")
            .and_then(GmValue::as_f32)
            .filter(|v| *v >= 0.0)
            .unwrap_or(0.0);
        let max_camp_time_s = sub
            .get_ci("MaxCampTime")
            .and_then(GmValue::as_f32)
            .filter(|v| *v >= 0.0)
            .unwrap_or(0.0);
        let role_priority_bonus = sub
            .get_ci("RolePriorityBonus")
            .and_then(GmValue::as_f32)
            .map(|v| v.clamp(0.0, 1.5));

        out.spots.push(ImportedSpot {
            name: key.clone(),
            goal_type,
            hint_kind,
            team,
            class: default_class,
            pos,
            aim,
            priority,
            max_users,
            tag_name,
            stance,
            radius,
            min_camp_time_s,
            max_camp_time_s,
            role_priority_bonus,
        });
    }
}

fn classify_gm_goal_for_toml(
    raw: &str,
) -> Option<(&'static str, &'static str, Option<&'static str>, f32)> {
    let u = raw.trim().to_ascii_uppercase();
    let matched = |prefix: &str| {
        u == prefix || (u.starts_with(prefix) && u.as_bytes().get(prefix.len()) == Some(&b'_'))
    };
    const RULES: &[(&str, &str, &str, Option<&str>, f32)] = &[
        ("ROUTE", "ROUTE", "camp", None, 0.30),
        (
            "ARTILLERY_S",
            "ARTILLERY_S",
            "airstrike",
            Some("fieldops"),
            0.50,
        ),
        (
            "ARTILLERY_D",
            "ARTILLERY_D",
            "airstrike",
            Some("fieldops"),
            0.50,
        ),
        (
            "CALLARTILLERY",
            "CALLARTILLERY",
            "airstrike",
            Some("fieldops"),
            0.70,
        ),
        (
            "AIRSTRIKE",
            "AIRSTRIKE",
            "airstrike",
            Some("fieldops"),
            0.70,
        ),
        (
            "MOBILEMORTAR",
            "MOBILEMORTAR",
            "mortar",
            Some("soldier"),
            0.65,
        ),
        ("MOBILEMG42", "MOBILEMG42", "defense", Some("soldier"), 0.65),
        ("SNIPE", "SNIPE", "snipe", Some("covertops"), 0.60),
        ("SMOKEBOMB", "SMOKEBOMB", "camp", Some("covertops"), 0.60),
        ("PLANTMINE", "PLANTMINE", "defense", Some("engineer"), 0.62),
        ("DEFEND", "DEFEND", "defense", None, 0.70),
        ("ATTACK", "ATTACK", "camp", None, 0.70),
        ("CAMP", "CAMP", "camp", None, 0.55),
        ("GRENADE", "GRENADE", "camp", None, 0.60),
        ("SWITCH", "SWITCH", "camp", None, 0.70),
        ("MOVER", "MOVER", "camp", None, 0.65),
        ("RIDE", "MOVER", "camp", None, 0.65),
        ("PATROL", "PATROL", "defense", None, 0.50),
    ];
    RULES
        .iter()
        .find(|(prefix, ..)| matched(prefix))
        .map(|&(_, goal_type, hint_kind, class, prio)| (goal_type, hint_kind, class, prio))
}

fn infer_toml_team(name: &str, explicit: Option<&GmValue>) -> &'static str {
    if let Some(v) = explicit {
        if let Some(s) = v.as_str() {
            let l = s.to_ascii_lowercase();
            if l.contains("axis") {
                return "axis";
            }
            if l.contains("allies") || l.contains("allied") {
                return "allies";
            }
        } else if let Some(n) = v.as_f32() {
            let i = n.round() as i32;
            if i == 1 {
                return "axis";
            }
            if i == 2 {
                return "allies";
            }
        }
    }
    let lower = name.to_ascii_lowercase();
    let has_axis = lower.contains("axis");
    let has_allies = lower.contains("allies") || lower.contains("allied");
    match (has_axis, has_allies) {
        (true, false) => "axis",
        (false, true) => "allies",
        _ => "both",
    }
}
