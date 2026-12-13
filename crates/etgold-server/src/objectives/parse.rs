//! Entity-lump parsing and sanitization helpers for map objectives and cabinets.

use std::collections::HashMap;

use etgold_bsp::parse_vec3;
use glam::Vec3;

use super::carryables::{
    parse_objective_id_list, parse_target_list, sanitize_announce, sanitize_vo_key,
};
use super::types::{
    CABINET_INFINITE_STOCK, Cabinet, DEFAULT_AMMO_RATE, DEFAULT_BUILD_TIME_MS,
    DEFAULT_CABINET_RADIUS, DEFAULT_CHARGE_BAR_REQ, DEFAULT_HEAL_RATE, DEFAULT_OBJECTIVE_RADIUS,
    MAX_CABINET_RATE, MAX_CABINET_TOTAL, MAX_SOLID_BOXES, ObjectiveDef, ObjectiveEffect,
    ObjectiveKind, ObjectiveTeamRule,
};
use crate::interest::EntityTeam;

/// `true` for keys meaning "yes".
pub(super) fn parse_bool(raw: Option<&String>, default: bool, key: &str, id: &str) -> bool {
    match raw.map(|s| s.trim()) {
        None | Some("") => default,
        Some("1" | "true" | "yes") => true,
        Some("0" | "false" | "no") => false,
        Some(other) => {
            tracing::warn!(
                objective = id,
                key,
                value = other,
                "bad boolean; using default"
            );
            default
        }
    }
}

pub(super) fn parse_team_rule(raw: &str) -> Option<ObjectiveTeamRule> {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("axis") || t.eq_ignore_ascii_case("red") || t == "1" {
        Some(ObjectiveTeamRule::Fixed(EntityTeam::Axis))
    } else if t.eq_ignore_ascii_case("allies") || t.eq_ignore_ascii_case("blue") || t == "2" {
        Some(ObjectiveTeamRule::Fixed(EntityTeam::Allies))
    } else if t.eq_ignore_ascii_case("owner") {
        Some(ObjectiveTeamRule::RegionOwner)
    } else {
        None
    }
}

/// Keep a display string safe inside quoted server commands.
pub(super) fn sanitize_text(raw: &str, max: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | ';' | '%'))
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(super) fn parse_hud(ent: &HashMap<String, String>) -> super::ObjectiveHud {
    super::ObjectiveHud {
        label: ent
            .get("hud_label")
            .map(|s| sanitize_text(s, 24))
            .filter(|s| !s.is_empty()),
        primary: match ent.get("hud_priority").map(|s| s.trim()) {
            Some("primary") => Some(true),
            Some("secondary") => Some(false),
            _ => None,
        },
        hide_marker: !parse_bool(ent.get("hud_marker"), true, "hud_marker", "objective"),
    }
}

/// Accept a VFS model path: relative, no `..`, `.glb` / `.gltf` / `.md3` / `.mdc`.
pub(crate) fn sanitize_model_path(raw: Option<&String>, id: &str, key: &str) -> String {
    let Some(p) = raw.map(|s| s.trim().replace('\\', "/")) else {
        return String::new();
    };
    if p.is_empty() {
        return p;
    }
    let lower = p.to_ascii_lowercase();
    let ok_ext = [".glb", ".gltf", ".md3", ".mdc"]
        .iter()
        .any(|e| lower.ends_with(e));
    if p.len() > 200
        || p.starts_with('/')
        || p.split('/').any(|seg| seg == "..")
        || !ok_ext
        || p.chars().any(|c| c.is_control() || c == '"' || c == ';')
    {
        tracing::warn!(objective = id, key, path = %p, "rejected objective model path");
        return String::new();
    }
    p
}

fn parse_boxes(raw: Option<&String>, id: &str) -> Vec<(Vec3, Vec3)> {
    let mut out = Vec::new();
    let Some(raw) = raw else {
        return out;
    };
    for part in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let nums: Vec<f32> = part
            .split_whitespace()
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if nums.len() != 6 || nums.iter().any(|v| !v.is_finite() || v.abs() > 65_536.0) {
            tracing::warn!(objective = id, box_ = part, "bad solid box; skipped");
            continue;
        }
        let a = Vec3::new(nums[0], nums[1], nums[2]);
        let b = Vec3::new(nums[3], nums[4], nums[5]);
        let (mins, maxs) = (a.min(b), a.max(b));
        if (maxs - mins).min_element() < 1.0 {
            tracing::warn!(objective = id, box_ = part, "degenerate solid box; skipped");
            continue;
        }
        if out.len() >= MAX_SOLID_BOXES {
            tracing::warn!(objective = id, "too many solid boxes; extra boxes ignored");
            break;
        }
        out.push((mins, maxs));
    }
    out
}

pub(super) use crate::world::parse_entity_blocks;

pub(super) fn parse_objective(ent: &HashMap<String, String>) -> Option<ObjectiveDef> {
    let Some(id) = ent
        .get("objective_id")
        .map(|s| sanitize_text(s, 48))
        .filter(|s| !s.is_empty() && !s.contains(':') && !s.contains(' '))
    else {
        tracing::warn!("egw_objective without a valid objective_id; skipped");
        return None;
    };
    let name = ent
        .get("objective_name")
        .map(|s| sanitize_text(s, 64))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.clone());
    let origin = match ent.get("origin").map(|s| parse_vec3(s)) {
        Some(Some(o)) => o,
        _ => {
            tracing::warn!(objective = %id, "egw_objective without a valid origin; skipped");
            return None;
        }
    };
    let yaw_deg = ent
        .get("angle")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let kind = match ent
        .get("kind")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("constructible") => ObjectiveKind::Constructible,
        Some("destructible") | None | Some("") => ObjectiveKind::Destructible,
        Some(other) => {
            tracing::warn!(objective = %id, kind = other, "unknown kind; using destructible");
            ObjectiveKind::Destructible
        }
    };
    let team = match ent.get("team").map(String::as_str) {
        None | Some("") => {
            tracing::warn!(objective = %id, "egw_objective without team; using owner");
            ObjectiveTeamRule::RegionOwner
        }
        Some(raw) => parse_team_rule(raw).unwrap_or_else(|| {
            tracing::warn!(objective = %id, team = raw, "unknown team; using owner");
            ObjectiveTeamRule::RegionOwner
        }),
    };
    let region_id = ent
        .get("region_id")
        .map(|s| sanitize_text(s, 32))
        .filter(|s| !s.is_empty());
    if team == ObjectiveTeamRule::RegionOwner && region_id.is_none() {
        tracing::warn!(objective = %id, "team owner without region_id: nobody can build it");
    }
    let radius = ent
        .get("radius")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && (16.0..=4096.0).contains(r))
        .unwrap_or(DEFAULT_OBJECTIVE_RADIUS);
    let build_time_ms = ent
        .get("build_time_ms")
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|t| (250..=600_000).contains(t))
        .unwrap_or(DEFAULT_BUILD_TIME_MS);
    let charge_bar_req = ent
        .get("chargebarreq")
        .or_else(|| ent.get("constructible_chargebarreq"))
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.0..=10.0).contains(v))
        .unwrap_or(DEFAULT_CHARGE_BAR_REQ);
    let effect = match ent
        .get("effect")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("" | "none") => ObjectiveEffect::None,
        Some("radar_intel") => ObjectiveEffect::RadarIntel,
        Some("vehicle_depot") => ObjectiveEffect::VehicleDepot,
        Some("command_post") => ObjectiveEffect::CommandPost,
        Some("bridge") => ObjectiveEffect::Bridge,
        Some(other) => {
            tracing::warn!(objective = %id, effect = other, "unknown effect; using none");
            ObjectiveEffect::None
        }
    };
    if effect == ObjectiveEffect::CommandPost && region_id.is_none() {
        tracing::warn!(objective = %id, "command_post objective without region_id has no effect");
    }
    Some(ObjectiveDef {
        hud: super::parse::parse_hud(ent),
        rebuildable: parse_bool(ent.get("rebuildable"), true, "rebuildable", &id),
        satchel: parse_bool(ent.get("satchel"), false, "satchel", &id),
        model_built: sanitize_model_path(ent.get("model_built"), &id, "model_built"),
        model_unbuilt: sanitize_model_path(ent.get("model_unbuilt"), &id, "model_unbuilt"),
        model_destroyed: sanitize_model_path(ent.get("model_destroyed"), &id, "model_destroyed"),
        solid_boxes: parse_boxes(ent.get("solid_boxes"), &id),
        solid_boxes_unbuilt: parse_boxes(ent.get("solid_boxes_unbuilt"), &id),
        solid_boxes_destroyed: parse_boxes(ent.get("solid_boxes_destroyed"), &id),
        requires_objectives: parse_objective_id_list(ent.get("requires_objectives")),
        on_built_target: parse_target_list(ent.get("on_built_target")),
        on_destroyed_target: parse_target_list(ent.get("on_destroyed_target")),
        announce_built: sanitize_announce(ent.get("announce_built")),
        announce_destroyed: sanitize_announce(ent.get("announce_destroyed")),
        announce_construction_started: sanitize_announce(ent.get("announce_construction_started")),
        vo_built_axis: sanitize_vo_key(ent.get("vo_built_axis"), &id, "vo_built_axis"),
        vo_built_allies: sanitize_vo_key(ent.get("vo_built_allies"), &id, "vo_built_allies"),
        vo_destroyed_axis: sanitize_vo_key(ent.get("vo_destroyed_axis"), &id, "vo_destroyed_axis"),
        vo_destroyed_allies: sanitize_vo_key(
            ent.get("vo_destroyed_allies"),
            &id,
            "vo_destroyed_allies",
        ),
        id,
        name,
        origin,
        yaw_deg,
        kind,
        team,
        region_id,
        radius,
        build_time_ms,
        charge_bar_req,
        effect,
    })
}

pub(super) fn parse_cabinet(ent: &HashMap<String, String>, health: bool) -> Option<Cabinet> {
    let Some(origin) = ent.get("origin").and_then(|s| parse_vec3(s)) else {
        tracing::warn!(health, "cabinet without a valid origin; skipped");
        return None;
    };
    let radius = ent
        .get("radius")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && (8.0..=2048.0).contains(r))
        .unwrap_or(DEFAULT_CABINET_RADIUS);
    let team = match ent.get("team").map(|s| s.trim()) {
        None | Some("") => None,
        Some(t) if t.eq_ignore_ascii_case("any") => None,
        Some(t) => {
            let rule = parse_team_rule(t);
            if rule.is_none() {
                tracing::warn!(team = t, "unknown cabinet team; using any");
            }
            rule
        }
    };
    let yaw_deg = ent
        .get("angle")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let (rate_key, total_key, default_rate) = if health {
        ("healrate", "healtotal", DEFAULT_HEAL_RATE)
    } else {
        ("ammorate", "ammototal", DEFAULT_AMMO_RATE)
    };
    let rate = ent
        .get(rate_key)
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map_or(default_rate, |r| r.clamp(0, MAX_CABINET_RATE));
    // `atoi(healtotal) <= 0` means unlimited.
    let total = ent
        .get(total_key)
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|&t| t > 0)
        .map_or(CABINET_INFINITE_STOCK, |t| t.min(MAX_CABINET_TOTAL));
    Some(Cabinet {
        health,
        origin,
        radius,
        team,
        region_id: ent
            .get("region_id")
            .map(|s| sanitize_text(s, 32))
            .filter(|s| !s.is_empty()),
        yaw_deg,
        static_stand: parse_bool(ent.get("static_stand"), false, "static_stand", "cabinet"),
        rate,
        total,
        stock: total,
        next_regen_ms: 0,
        entity: None,
    })
}
