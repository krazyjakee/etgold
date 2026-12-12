//! TOML serialization/parsing and atomic file persistence for authored `.bot.toml` and
//! `.navlinks.toml` files.

use std::fmt::Write as _;
use std::path::Path;

use etgold_bsp::{
    NAV_AREA_DROP, NAV_AREA_JUMP_PAD, NAV_AREA_LADDER, NAV_AREA_TELEPORT, NavOffMeshLink,
};
use glam::Vec3;

use super::is_valid_world_pos;
use crate::bots::{
    BotClass, BotHintSpotKind, BotRoleMask, BotTeam, ClassicGoal, ClassicGoalKind, GoalStance,
};
use crate::server::bots_bridge::commands::parse_bool_toggle;

/// Hard cap on custom off-mesh navlink overrides accepted from one `.navlinks.toml` file.
pub(in crate::server::bots_bridge) const MAX_CUSTOM_NAVLINKS: usize = 1_024;

/// Parsed custom off-mesh navlink override stored in
/// `<fs_homepath>/<fs_game>/maps/<map>.navlinks.toml`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::server::bots_bridge) struct CustomNavLinkEntry {
    pub area_flags: u32,
    pub start: Vec3,
    pub end: Vec3,
    pub radius: f32,
    pub bidirectional: bool,
}

/// Parse an authored off-mesh link kind token (`ladder` | `jump` | `drop` | `teleport`).
pub(super) fn parse_nav_link_kind(token: &str) -> Option<(u32, &'static str, bool)> {
    match token.trim().to_ascii_lowercase().as_str() {
        "ladder" => Some((NAV_AREA_LADDER, "ladder", true)),
        "jump" | "jumppad" | "jump_pad" => Some((NAV_AREA_JUMP_PAD, "jump", false)),
        "drop" | "ledge" => Some((NAV_AREA_DROP, "drop", false)),
        "teleport" | "teleporter" => Some((NAV_AREA_TELEPORT, "teleport", false)),
        _ => None,
    }
}

/// Human-readable label for an off-mesh link's `area_flags`.
pub(super) fn nav_link_kind_label(area_flags: u32) -> &'static str {
    if (area_flags & NAV_AREA_LADDER) != 0 {
        "ladder"
    } else if (area_flags & NAV_AREA_JUMP_PAD) != 0 {
        "jump"
    } else if (area_flags & NAV_AREA_DROP) != 0 {
        "drop"
    } else if (area_flags & NAV_AREA_TELEPORT) != 0 {
        "teleport"
    } else {
        "custom"
    }
}

/// Short canonical Omni-Bot type label for a [`ClassicGoalKind`].
pub(super) fn goal_kind_label(kind: &ClassicGoalKind) -> &'static str {
    match kind {
        ClassicGoalKind::BuildConstructible { .. } => "BUILD",
        ClassicGoalKind::PlantExplosive { .. } => "PLANT",
        ClassicGoalKind::CheckpointFlag { .. } => "CHECKPOINT",
        ClassicGoalKind::CarryableFlag { .. } => "FLAG",
        ClassicGoalKind::FlagDropoff { .. } => "CAPPOINT",
        ClassicGoalKind::StaticEmplacement { .. } => "MOUNTMG42",
        ClassicGoalKind::Cabinet { .. } => "CABINET",
        ClassicGoalKind::InteractiveSwitch { .. } => "SWITCH",
        ClassicGoalKind::EscortVehicle { .. } => "ESCORT_VEHICLE",
        ClassicGoalKind::TacticalSpot { kind, .. } => match kind {
            BotHintSpotKind::Camp => "CAMP",
            BotHintSpotKind::Snipe => "SNIPE",
            BotHintSpotKind::Mortar => "MOBILEMORTAR",
            BotHintSpotKind::Airstrike => "AIRSTRIKE",
            BotHintSpotKind::Defense => "DEFEND",
        },
        ClassicGoalKind::Attack { .. } => "ATTACK",
        ClassicGoalKind::Defend { .. } => "DEFEND",
        ClassicGoalKind::Camp { .. } => "CAMP",
        ClassicGoalKind::Snipe { .. } => "SNIPE",
        ClassicGoalKind::Patrol { .. } => "PATROL",
        ClassicGoalKind::MobileMg42 { .. } => "MOBILEMG42",
        ClassicGoalKind::MobileMortar { .. } => "MOBILEMORTAR",
        ClassicGoalKind::CallArtillery { .. } => "CALLARTILLERY",
        ClassicGoalKind::ArtilleryTarget { dynamic: false, .. } => "ARTILLERY_S",
        ClassicGoalKind::ArtilleryTarget { dynamic: true, .. } => "ARTILLERY_D",
        ClassicGoalKind::Airstrike { .. } => "AIRSTRIKE",
        ClassicGoalKind::SmokeBomb { .. } => "SMOKEBOMB",
        ClassicGoalKind::Grenade { .. } => "GRENADE",
        ClassicGoalKind::PlantMine { .. } => "PLANTMINE",
        ClassicGoalKind::Satchel { .. } => "SATCHEL",
        ClassicGoalKind::Tripmine { .. } => "TRIPMINE",
        ClassicGoalKind::MoverRide { .. } => "MOVER",
        ClassicGoalKind::Escort { .. } => "ESCORT",
        ClassicGoalKind::Mount { .. } => "MOUNT",
    }
}

/// Format a [`BotRoleMask`] into a compact pipe-separated string (e.g. `ATTACKER1|INFILTRATOR`).
pub(super) fn format_role_mask(mask: BotRoleMask) -> String {
    if mask.is_empty() {
        return "NONE".to_owned();
    }
    const ROLES: [(BotRoleMask, &str); 15] = [
        (BotRoleMask::ATTACKER, "ATTACKER"),
        (BotRoleMask::ATTACKER1, "ATTACKER1"),
        (BotRoleMask::ATTACKER2, "ATTACKER2"),
        (BotRoleMask::ATTACKER3, "ATTACKER3"),
        (BotRoleMask::DEFENDER, "DEFENDER"),
        (BotRoleMask::DEFENDER1, "DEFENDER1"),
        (BotRoleMask::DEFENDER2, "DEFENDER2"),
        (BotRoleMask::DEFENDER3, "DEFENDER3"),
        (BotRoleMask::INFILTRATOR, "INFILTRATOR"),
        (BotRoleMask::ESCORT, "ESCORT"),
        (BotRoleMask::ROAMER, "ROAMER"),
        (BotRoleMask::AMBUSHER, "AMBUSHER"),
        (BotRoleMask::SNIPER, "SNIPER"),
        (BotRoleMask::OFFENSECAP, "OFFENSECAP"),
        (BotRoleMask::DEFENSECAP, "DEFENSECAP"),
    ];
    let mut parts = Vec::new();
    for (bit, name) in ROLES {
        if mask.contains(bit) {
            parts.push(name);
        }
    }
    parts.join("|")
}

/// Parse one or more `|` / `,`-separated Omni-Bot role tokens (e.g. `"ROLE.DEFENDER1|SNIPER"`).
pub(super) fn parse_role_mask_expr(raw: &str) -> Option<BotRoleMask> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut mask = BotRoleMask::NONE;
    for part in trimmed.split(['|', ',']) {
        let parsed = BotRoleMask::parse(part.trim())?;
        mask.insert(parsed);
    }
    Some(mask)
}

fn escape_toml_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' | '\t' | '\0' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub(super) fn goal_team_str(goal: &ClassicGoal) -> &'static str {
    let ax = goal.props.is_available_for(BotTeam::Axis);
    let al = goal.props.is_available_for(BotTeam::Allies);
    match (ax, al) {
        (true, false) => "axis",
        (false, true) => "allies",
        _ => "both",
    }
}

pub(super) fn goal_stance_str(stance: GoalStance) -> &'static str {
    match stance {
        GoalStance::Stand => "stand",
        GoalStance::Crouch => "crouch",
        GoalStance::Prone => "prone",
    }
}

fn bot_class_toml_str(class: BotClass) -> &'static str {
    match class {
        BotClass::Soldier => "soldier",
        BotClass::Medic => "medic",
        BotClass::Engineer => "engineer",
        BotClass::FieldOps => "fieldops",
        BotClass::CovertOps => "covertops",
    }
}

fn goal_to_hint_spot_kind(kind: &ClassicGoalKind) -> &'static str {
    match kind {
        ClassicGoalKind::Snipe { .. } => "snipe",
        ClassicGoalKind::MobileMortar { .. } => "mortar",
        ClassicGoalKind::Airstrike { .. } | ClassicGoalKind::CallArtillery { .. } => "airstrike",
        ClassicGoalKind::Defend { .. }
        | ClassicGoalKind::MobileMg42 { .. }
        | ClassicGoalKind::PlantMine { .. }
        | ClassicGoalKind::Tripmine { .. } => "defense",
        ClassicGoalKind::TacticalSpot { kind, .. } => match kind {
            BotHintSpotKind::Camp => "camp",
            BotHintSpotKind::Snipe => "snipe",
            BotHintSpotKind::Mortar => "mortar",
            BotHintSpotKind::Airstrike => "airstrike",
            BotHintSpotKind::Defense => "defense",
        },
        _ => "camp",
    }
}

/// Serialize authored/tactical goals (`entity_index.is_none()`) into `.bot.toml` syntax fully
/// compatible with [`crate::bots::ClassicBotHints::parse_toml`].
#[must_use]
pub(super) fn serialize_goals_to_bot_toml(map_name: &str, goals: &[ClassicGoal]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# ETGold authored map goals for '{}'",
        escape_toml_string(map_name)
    );
    let _ = writeln!(
        out,
        "# Format compatible with ClassicBotHints::parse_toml (Z-up Quake units)\n"
    );

    for goal in goals {
        if goal.entity_index.is_some() {
            continue;
        }
        let kind_str = goal_to_hint_spot_kind(&goal.kind);
        let team_str = goal_team_str(goal);
        let max_users = goal.slot_caps.max_in_use.clamp(1, 8);
        let fallback_aim = match goal.kind {
            ClassicGoalKind::TacticalSpot { aim_dir, .. } => aim_dir,
            _ => None,
        };
        let aim = goal.props.aim_vectors.first().copied().or(fallback_aim);
        let fallback_class = match goal.kind {
            ClassicGoalKind::TacticalSpot {
                preferred_class, ..
            } => preferred_class,
            _ => None,
        };
        let preferred_class = goal
            .props
            .class_allowlist
            .first()
            .copied()
            .or(fallback_class);

        let _ = writeln!(out, "[[spot]]");
        let _ = writeln!(out, "name = \"{}\"", escape_toml_string(&goal.name));
        let _ = writeln!(out, "kind = \"{kind_str}\"");
        let _ = writeln!(out, "goal_type = \"{}\"", goal_kind_label(&goal.kind));
        let _ = writeln!(out, "team = \"{team_str}\"");
        let _ = writeln!(
            out,
            "pos = [{:.2}, {:.2}, {:.2}]",
            goal.pos.x, goal.pos.y, goal.pos.z
        );
        if let Some(a) = aim {
            let _ = writeln!(out, "aim = [{:.4}, {:.4}, {:.4}]", a.x, a.y, a.z);
        }
        if let Some(cls) = preferred_class {
            let _ = writeln!(out, "class = \"{}\"", bot_class_toml_str(cls));
        }
        let _ = writeln!(out, "priority = {:.2}", goal.base_priority.clamp(0.1, 1.5));
        let _ = writeln!(out, "max_users = {max_users}");
        let _ = writeln!(out, "radius = {:.1}", goal.props.radius);
        let _ = writeln!(out, "stance = \"{}\"", goal_stance_str(goal.props.stance));
        if goal.props.min_camp_time_ms > 0 {
            let _ = writeln!(
                out,
                "min_camp_time = {:.2}",
                (goal.props.min_camp_time_ms as f32) / 1_000.0
            );
        }
        if goal.props.max_camp_time_ms > 0 {
            let _ = writeln!(
                out,
                "max_camp_time = {:.2}",
                (goal.props.max_camp_time_ms as f32) / 1_000.0
            );
        }
        if !goal.props.role_mask.is_empty() {
            let _ = writeln!(out, "role = \"{}\"", format_role_mask(goal.props.role_mask));
        }
        if !goal.active {
            let _ = writeln!(out, "enabled = false");
        }
        out.push('\n');
    }
    out
}

/// Serialize custom off-mesh navmesh links into bounded `.navlinks.toml` syntax.
#[must_use]
pub(super) fn serialize_navlinks_toml(map_name: &str, links: &[NavOffMeshLink]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# ETGold custom off-mesh navlink overrides for '{}'",
        escape_toml_string(map_name)
    );
    let _ = writeln!(out, "# Native id Tech 3 Z-up Quake units\n");
    for link in links.iter().take(MAX_CUSTOM_NAVLINKS) {
        let kind = nav_link_kind_label(link.area_flags);
        let _ = writeln!(out, "[[nav_link]]");
        let _ = writeln!(out, "kind = \"{kind}\"");
        let _ = writeln!(
            out,
            "start = [{:.2}, {:.2}, {:.2}]",
            link.start.x, link.start.y, link.start.z
        );
        let _ = writeln!(
            out,
            "end = [{:.2}, {:.2}, {:.2}]",
            link.end.x, link.end.y, link.end.z
        );
        let _ = writeln!(out, "radius = {:.1}", link.radius.clamp(12.0, 256.0));
        let _ = writeln!(out, "bidirectional = {}", link.bidirectional);
        out.push('\n');
    }
    out
}

/// Parse bounded `.navlinks.toml` custom off-mesh overrides without external parser crates.
pub(in crate::server::bots_bridge) fn parse_navlinks_toml(
    input: &str,
) -> Result<Vec<CustomNavLinkEntry>, String> {
    #[derive(Default)]
    struct PartialLink {
        area_flags: Option<u32>,
        start: Option<Vec3>,
        end: Option<Vec3>,
        radius: Option<f32>,
        bidirectional: Option<bool>,
    }

    fn flush(
        cur: &mut Option<PartialLink>,
        out: &mut Vec<CustomNavLinkEntry>,
        line_no: usize,
    ) -> Result<(), String> {
        let Some(p) = cur.take() else {
            return Ok(());
        };
        if out.len() >= MAX_CUSTOM_NAVLINKS {
            return Ok(());
        }
        let area_flags = p
            .area_flags
            .ok_or_else(|| format!("line {line_no}: [[nav_link]] missing 'kind'"))?;
        let start = p
            .start
            .ok_or_else(|| format!("line {line_no}: [[nav_link]] missing 'start'"))?;
        let end = p
            .end
            .ok_or_else(|| format!("line {line_no}: [[nav_link]] missing 'end'"))?;
        if !is_valid_world_pos(start) || !is_valid_world_pos(end) {
            return Err(format!(
                "line {line_no}: [[nav_link]] coordinates out of bounds"
            ));
        }
        let radius = p.radius.unwrap_or(32.0).clamp(12.0, 256.0);
        let default_bidir = (area_flags & NAV_AREA_LADDER) != 0;
        let bidirectional = p.bidirectional.unwrap_or(default_bidir);
        out.push(CustomNavLinkEntry {
            area_flags,
            start,
            end,
            radius,
            bidirectional,
        });
        Ok(())
    }

    let mut out = Vec::new();
    let mut current: Option<PartialLink> = None;

    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("[[") && line.ends_with("]]") {
            flush(&mut current, &mut out, line_no)?;
            let header = line[2..line.len() - 2].trim().to_ascii_lowercase();
            if header == "nav_link" {
                current = Some(PartialLink::default());
            }
            continue;
        }
        let Some(link) = current.as_mut() else {
            continue;
        };
        let Some((raw_k, raw_v)) = line.split_once('=') else {
            return Err(format!("line {line_no}: expected 'key = value'"));
        };
        let key = raw_k.trim().to_ascii_lowercase();
        let val = raw_v.trim();
        match key.as_str() {
            "kind" => {
                let s = val.trim_matches('"').trim();
                let (flags, _, _) = parse_nav_link_kind(s)
                    .ok_or_else(|| format!("line {line_no}: invalid nav_link kind '{s}'"))?;
                link.area_flags = Some(flags);
            }
            "start" => link.start = Some(parse_toml_vec3_inline(val, line_no)?),
            "end" => link.end = Some(parse_toml_vec3_inline(val, line_no)?),
            "radius" => {
                let r = val
                    .parse::<f32>()
                    .map_err(|_| format!("line {line_no}: invalid radius '{val}'"))?;
                if !r.is_finite() {
                    return Err(format!("line {line_no}: non-finite radius"));
                }
                link.radius = Some(r);
            }
            "bidirectional" => {
                let b = parse_bool_toggle(val)
                    .ok_or_else(|| format!("line {line_no}: invalid boolean '{val}'"))?;
                link.bidirectional = Some(b);
            }
            _ => {}
        }
    }
    flush(&mut current, &mut out, input.lines().count())?;
    Ok(out)
}

fn parse_toml_vec3_inline(val: &str, line_no: usize) -> Result<Vec3, String> {
    let trimmed = val.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| format!("line {line_no}: expected [x, y, z] array"))?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return Err(format!("line {line_no}: expected 3 coordinates in vec3"));
    }
    let x = parts[0]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid x '{}'", parts[0]))?;
    let y = parts[1]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid y '{}'", parts[1]))?;
    let z = parts[2]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid z '{}'", parts[2]))?;
    let v = Vec3::new(x, y, z);
    if !v.is_finite() {
        return Err(format!("line {line_no}: non-finite vec3"));
    }
    Ok(v)
}

pub(super) fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    if path.parent().is_none() {
        return Err("target path has no parent directory".to_owned());
    }
    crate::persist::write_bytes_atomic(path, content.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}
