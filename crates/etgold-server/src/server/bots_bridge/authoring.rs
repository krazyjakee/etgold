//! In-game live goal & navmesh authoring commands (`bot goal_*`, `bot nav_*`) with strict
//! permission/cheat validation and path-traversal protection.

use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use etgold_bsp::{
    EGW_HARD_COORD_BOUND, MAX_NAV_OFFMESH_LINKS, NAV_AREA_DROP, NAV_AREA_JUMP_PAD, NAV_AREA_LADDER,
    NAV_AREA_TELEPORT, NavOffMeshLink,
};
use etgold_cvar::CmdArgs;
use etgold_physics::angle_vectors;
use glam::Vec3;

use super::commands::{BotCommandCaller, parse_bool_toggle};
use crate::bots::classic_modes::{DEFAULT_GOAL_RADIUS, MAX_GM_AIM_VECTORS};
use crate::bots::{
    BotClass, BotHintSpotKind, BotRoleMask, BotTeam, ClassicGoal, ClassicGoalKind, ClassicMapGoals,
    DEFAULT_NAV_SNAP_DISTANCE, GoalProperties, GoalSlotCaps, GoalStance, GoalTeamMask,
    OmniBotGoalType, RouteNode, SwitchMode, blackboard_goal_id, goal_name_matches_pattern,
};
use crate::server::DedicatedServer;

/// Hard cap on custom off-mesh navlink overrides accepted from one `.navlinks.toml` file.
pub(super) const MAX_CUSTOM_NAVLINKS: usize = 1_024;
/// Maximum allowed length of a sanitized authored map filename stem.
const MAX_MAP_STEM_LEN: usize = 96;
/// Maximum allowed length of an authored goal name.
const MAX_GOAL_NAME_LEN: usize = 128;

static AUTHOR_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Parsed custom off-mesh navlink override stored in
/// `<fs_homepath>/<fs_game>/maps/<map>.navlinks.toml`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CustomNavLinkEntry {
    pub area_flags: u32,
    pub start: Vec3,
    pub end: Vec3,
    pub radius: f32,
    pub bidirectional: bool,
}

/// Strictly validate and sanitize a map stem for writing under `<fs_homepath>/<fs_game>/maps/`.
///
/// Rejects empty strings, `.`/`..`, any `/`, `\`, NUL, `:`, whitespace, control characters,
/// or non-ASCII characters so untrusted arguments can never escape `maps/`.
pub(super) fn sanitize_authoring_map_stem(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("map name is empty".to_owned());
    }
    if trimmed.len() > MAX_MAP_STEM_LEN {
        return Err(format!(
            "map name exceeds maximum length ({MAX_MAP_STEM_LEN})"
        ));
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.contains(':')
    {
        return Err(format!(
            "invalid map name '{trimmed}': path traversal and separators are forbidden"
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "invalid map name '{trimmed}': only ASCII letters, digits, '_', and '-' are allowed"
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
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
fn parse_role_mask_expr(raw: &str) -> Option<BotRoleMask> {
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

fn goal_team_str(goal: &ClassicGoal) -> &'static str {
    let ax = goal.props.is_available_for(BotTeam::Axis);
    let al = goal.props.is_available_for(BotTeam::Allies);
    match (ax, al) {
        (true, false) => "axis",
        (false, true) => "allies",
        _ => "both",
    }
}

fn goal_stance_str(stance: GoalStance) -> &'static str {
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
pub(super) fn parse_navlinks_toml(input: &str) -> Result<Vec<CustomNavLinkEntry>, String> {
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

fn is_valid_world_pos(v: Vec3) -> bool {
    v.is_finite()
        && v.x.abs() <= EGW_HARD_COORD_BOUND
        && v.y.abs() <= EGW_HARD_COORD_BOUND
        && v.z.abs() <= EGW_HARD_COORD_BOUND
}

fn parse_vec3_tokens(x_s: &str, y_s: &str, z_s: &str) -> Option<Vec3> {
    let x = x_s.trim().parse::<f32>().ok()?;
    let y = y_s.trim().parse::<f32>().ok()?;
    let z = z_s.trim().parse::<f32>().ok()?;
    let v = Vec3::new(x, y, z);
    v.is_finite().then_some(v)
}

fn validate_goal_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("goal name cannot be empty".to_owned());
    }
    if trimmed.len() > MAX_GOAL_NAME_LEN {
        return Err(format!(
            "goal name exceeds maximum length ({MAX_GOAL_NAME_LEN})"
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\\' || c == ';')
    {
        return Err("goal name contains forbidden characters".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn write_text_atomic(path: &Path, content: &str) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err("target path has no parent directory".to_owned());
    };
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    let seq = AUTHOR_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("author.tmp");
    let tmp_path = parent.join(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
    fs::write(&tmp_path, content.as_bytes()).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("failed to write {}: {e}", tmp_path.display())
    })?;
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("failed to move {} into place: {e}", path.display())
    })
}

fn apply_team_mask_to_goal(goal: &mut ClassicGoal, mask: GoalTeamMask) {
    goal.props
        .set_available_for(BotTeam::Axis, mask.includes(BotTeam::Axis));
    goal.props
        .set_available_for(BotTeam::Allies, mask.includes(BotTeam::Allies));
    goal.active = goal.props.any_team_available();
    match &mut goal.kind {
        ClassicGoalKind::BuildConstructible { owner_team, .. } => *owner_team = mask,
        ClassicGoalKind::PlantExplosive { attacker_team, .. } => *attacker_team = mask,
        ClassicGoalKind::FlagDropoff { delivery_team } => *delivery_team = mask,
        ClassicGoalKind::StaticEmplacement { team_mask, .. }
        | ClassicGoalKind::InteractiveSwitch { team_mask, .. }
        | ClassicGoalKind::TacticalSpot { team_mask, .. }
        | ClassicGoalKind::Attack { team_mask }
        | ClassicGoalKind::Defend { team_mask }
        | ClassicGoalKind::Camp { team_mask }
        | ClassicGoalKind::Snipe { team_mask }
        | ClassicGoalKind::Patrol { team_mask, .. }
        | ClassicGoalKind::MobileMg42 { team_mask }
        | ClassicGoalKind::MobileMortar { team_mask, .. }
        | ClassicGoalKind::CallArtillery { team_mask, .. }
        | ClassicGoalKind::ArtilleryTarget { team_mask, .. }
        | ClassicGoalKind::Airstrike { team_mask }
        | ClassicGoalKind::SmokeBomb { team_mask }
        | ClassicGoalKind::Grenade { team_mask, .. }
        | ClassicGoalKind::PlantMine { team_mask, .. }
        | ClassicGoalKind::Satchel { team_mask, .. }
        | ClassicGoalKind::Tripmine { team_mask, .. }
        | ClassicGoalKind::MoverRide { team_mask, .. }
        | ClassicGoalKind::Mount { team_mask, .. } => *team_mask = mask,
        ClassicGoalKind::EscortVehicle { escort_team, .. }
        | ClassicGoalKind::Escort { escort_team, .. } => {
            if mask == GoalTeamMask::AxisOnly {
                *escort_team = BotTeam::Axis;
            } else if mask == GoalTeamMask::AlliesOnly {
                *escort_team = BotTeam::Allies;
            }
        }
        ClassicGoalKind::CheckpointFlag { .. }
        | ClassicGoalKind::CarryableFlag { .. }
        | ClassicGoalKind::Cabinet { .. } => {}
    }
}

fn build_authored_goal(goal_type: OmniBotGoalType, name: String, pos: Vec3) -> ClassicGoal {
    let id = blackboard_goal_id(&format!("authored:{name}"));
    let team_mask = GoalTeamMask::Both;
    let default_prio = match goal_type {
        OmniBotGoalType::Build
        | OmniBotGoalType::Plant
        | OmniBotGoalType::Checkpoint
        | OmniBotGoalType::Flag
        | OmniBotGoalType::CapPoint
        | OmniBotGoalType::Escort => 0.9,
        OmniBotGoalType::Attack | OmniBotGoalType::Defend => 0.70,
        OmniBotGoalType::CallArtillery | OmniBotGoalType::Airstrike => 0.68,
        OmniBotGoalType::MobileMg42 | OmniBotGoalType::MobileMortar => 0.65,
        OmniBotGoalType::PlantMine | OmniBotGoalType::SmokeBomb | OmniBotGoalType::Grenade => 0.62,
        OmniBotGoalType::Switch | OmniBotGoalType::Mover => 0.72,
        OmniBotGoalType::Snipe | OmniBotGoalType::Camp | OmniBotGoalType::Patrol => 0.55,
        OmniBotGoalType::ArtilleryStatic | OmniBotGoalType::ArtilleryDynamic => 0.40,
        OmniBotGoalType::Satchel | OmniBotGoalType::Tripmine | OmniBotGoalType::Mount => 0.65,
        OmniBotGoalType::Route => 0.30,
    };

    let mut props = GoalProperties {
        radius: DEFAULT_GOAL_RADIUS,
        ..GoalProperties::default()
    };

    let kind = match goal_type {
        OmniBotGoalType::Flag => ClassicGoalKind::CarryableFlag {
            owner_team: if team_mask == GoalTeamMask::AxisOnly {
                BotTeam::Allies
            } else {
                BotTeam::Axis
            },
            home_pos: pos,
            state: crate::bots::classic_modes::CarryableState::AtHome,
            paired_dropoff_id: None,
        },
        OmniBotGoalType::CapPoint => ClassicGoalKind::FlagDropoff {
            delivery_team: team_mask,
        },
        OmniBotGoalType::Escort => ClassicGoalKind::EscortVehicle {
            escort_team: if team_mask == GoalTeamMask::AxisOnly {
                BotTeam::Axis
            } else {
                BotTeam::Allies
            },
            damaged: false,
            has_turret: false,
            escort_radius: crate::bots::classic_modes::DEFAULT_VEHICLE_ESCORT_RADIUS,
            gunner_slot: None,
            at_destination: false,
        },
        OmniBotGoalType::Build => ClassicGoalKind::BuildConstructible {
            owner_team: team_mask,
            is_command_post: false,
            is_mg_nest: false,
            built: false,
            destructible_when_built: false,
        },
        OmniBotGoalType::Plant => ClassicGoalKind::PlantExplosive {
            attacker_team: team_mask,
            covert_satchel_ok: false,
            destroyed: false,
        },
        OmniBotGoalType::Checkpoint => ClassicGoalKind::CheckpointFlag {
            owner: None,
            locked: false,
        },
        OmniBotGoalType::Camp => ClassicGoalKind::Camp { team_mask },
        OmniBotGoalType::Defend => ClassicGoalKind::Defend { team_mask },
        OmniBotGoalType::Attack => ClassicGoalKind::Attack { team_mask },
        OmniBotGoalType::Snipe => {
            props.class_allowlist = vec![BotClass::CovertOps];
            ClassicGoalKind::Snipe { team_mask }
        }
        OmniBotGoalType::MobileMg42 => {
            props.class_allowlist = vec![BotClass::Soldier];
            ClassicGoalKind::MobileMg42 { team_mask }
        }
        OmniBotGoalType::MobileMortar => {
            props.class_allowlist = vec![BotClass::Soldier];
            ClassicGoalKind::MobileMortar {
                team_mask,
                target_vectors: Vec::new(),
            }
        }
        OmniBotGoalType::CallArtillery => {
            props.class_allowlist = vec![BotClass::FieldOps];
            ClassicGoalKind::CallArtillery {
                team_mask,
                target_goal_ids: Vec::new(),
            }
        }
        OmniBotGoalType::ArtilleryStatic => ClassicGoalKind::ArtilleryTarget {
            team_mask,
            dynamic: false,
        },
        OmniBotGoalType::ArtilleryDynamic => ClassicGoalKind::ArtilleryTarget {
            team_mask,
            dynamic: true,
        },
        OmniBotGoalType::Airstrike => {
            props.class_allowlist = vec![BotClass::FieldOps];
            ClassicGoalKind::Airstrike { team_mask }
        }
        OmniBotGoalType::SmokeBomb => {
            props.class_allowlist = vec![BotClass::CovertOps];
            ClassicGoalKind::SmokeBomb { team_mask }
        }
        OmniBotGoalType::Grenade => ClassicGoalKind::Grenade {
            team_mask,
            target_pos: pos + Vec3::X * 256.0,
            prime_ms: 0,
        },
        OmniBotGoalType::PlantMine => {
            props.class_allowlist = vec![BotClass::Engineer];
            ClassicGoalKind::PlantMine {
                team_mask,
                mine_radius: DEFAULT_GOAL_RADIUS,
                max_mines: 3,
                planted_mines: 0,
            }
        }
        OmniBotGoalType::Switch => ClassicGoalKind::InteractiveSwitch {
            target: name.clone(),
            is_tram_or_lift: false,
            team_mask,
            ready: true,
            mode: SwitchMode::OneShot,
        },
        OmniBotGoalType::Mover => ClassicGoalKind::MoverRide {
            team_mask,
            board_pos: pos,
            exit_pos: pos,
            moving: false,
            boardable: true,
        },
        OmniBotGoalType::Patrol => ClassicGoalKind::Patrol {
            team_mask,
            waypoints: vec![pos],
        },
        OmniBotGoalType::Satchel => {
            props.class_allowlist = vec![BotClass::CovertOps];
            ClassicGoalKind::Satchel {
                team_mask,
                target_pos: pos,
                detonated: false,
            }
        }
        OmniBotGoalType::Tripmine => {
            props.class_allowlist = vec![BotClass::Engineer];
            ClassicGoalKind::Tripmine {
                team_mask,
                armed: false,
            }
        }
        OmniBotGoalType::Mount => ClassicGoalKind::Mount {
            team_mask,
            vehicle_goal_id: None,
            occupied_by: None,
        },
        OmniBotGoalType::Route => ClassicGoalKind::Camp { team_mask },
    };

    let mut goal = ClassicGoal::new(id, name, pos, default_prio, GoalSlotCaps::new(1, 1), kind);
    goal.props = props;
    goal
}

impl DedicatedServer {
    /// Validate that `caller` is authorized to execute live bot authoring commands (`sv_cheats 1`
    /// or server console/RCON authorization).
    pub(super) fn check_authoring_permission(
        &self,
        caller: BotCommandCaller,
    ) -> Result<(), String> {
        match caller {
            BotCommandCaller::ConsoleOrRcon => Ok(()),
            BotCommandCaller::Client {
                slot_idx, is_admin, ..
            } => {
                let cheats = self.state.cvars.get_i32("sv_cheats").unwrap_or(0) != 0;
                if is_admin || cheats {
                    Ok(())
                } else {
                    tracing::debug!(
                        slot_idx,
                        "rejected unauthorized client bot authoring command"
                    );
                    Err(
                        "Permission denied: bot authoring requires sv_cheats 1 or server \
                         console/RCON authorization.\n"
                            .to_owned(),
                    )
                }
            }
        }
    }

    /// Resolve a safe write path strictly inside `<fs_homepath>/<fs_game>/maps/<stem><suffix>`.
    pub(super) fn resolve_safe_maps_write_path(
        &self,
        raw_map_name: &str,
        suffix: &str,
    ) -> Result<(String, PathBuf), String> {
        let Some(home_game_dir) = self.state.home_game_dir() else {
            return Err(
                "Cannot write map authoring file: fs_homepath or fs_game is invalid or unset."
                    .to_owned(),
            );
        };
        let stem = sanitize_authoring_map_stem(raw_map_name)?;
        let file_name = format!("{stem}{suffix}");
        let rel_file = Path::new(&file_name);
        let mut comps = rel_file.components();
        if !matches!(
            (comps.next(), comps.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return Err(format!("invalid target filename '{file_name}'"));
        }
        let maps_dir = home_game_dir.join("maps");
        let full_path = maps_dir.join(rel_file);
        if full_path.parent() != Some(maps_dir.as_path()) {
            return Err("resolved path escaped maps directory".to_owned());
        }
        Ok((stem, full_path))
    }

    /// Load and merge any persisted `.navlinks.toml` custom off-mesh overrides for `map_name` onto
    /// the currently active navmesh.
    pub(super) fn load_and_apply_navlinks_override(&mut self, map_name: &str) -> usize {
        let Ok((_, path)) = self.resolve_safe_maps_write_path(map_name, ".navlinks.toml") else {
            return 0;
        };
        if !path.is_file() {
            return 0;
        }
        let Ok(bytes) = fs::read(&path) else {
            return 0;
        };
        let text = etgold_vfs::decode_et_text(&bytes);
        let entries = match parse_navlinks_toml(&text) {
            Ok(e) => e,
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "ignoring invalid .navlinks.toml");
                return 0;
            }
        };
        let Some(mut nav) = self.state.world.navmesh().cloned() else {
            return 0;
        };
        let mut added = 0usize;
        for entry in entries {
            if nav.offmesh_links.len() >= MAX_NAV_OFFMESH_LINKS {
                break;
            }
            let duplicate = nav.offmesh_links.iter().any(|existing| {
                existing.area_flags == entry.area_flags
                    && existing.start.distance_squared(entry.start) < 1.0
                    && existing.end.distance_squared(entry.end) < 1.0
            });
            if duplicate {
                continue;
            }
            let start_poly = nav
                .find_nearest_poly(entry.start, DEFAULT_NAV_SNAP_DISTANCE)
                .map(|(p, _, _)| p);
            let end_poly = nav
                .find_nearest_poly(entry.end, DEFAULT_NAV_SNAP_DISTANCE)
                .map(|(p, _, _)| p);
            nav.offmesh_links.push(NavOffMeshLink {
                start: entry.start,
                end: entry.end,
                radius: entry.radius,
                area_flags: entry.area_flags,
                bidirectional: entry.bidirectional,
                start_poly,
                end_poly,
            });
            added += 1;
        }
        if added > 0 {
            self.set_navmesh(Some(nav));
            self.bot_runtime.invalidate_nav_caches();
        }
        self.bot_runtime
            .active_script_summary
            .navlinks_override_path = Some(path.to_string_lossy().into_owned());
        self.bot_runtime
            .active_script_summary
            .navlinks_override_count = added;
        added
    }

    pub(super) fn handle_goal_create(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 3 {
            return "Usage: bot goal_create <type> [name] [x y z]\n".to_owned();
        }
        let type_tok = args.argv(2);
        let is_escort = type_tok.eq_ignore_ascii_case("escort");
        let parsed_type = if is_escort {
            None
        } else {
            match OmniBotGoalType::parse_type_or_prefix(type_tok) {
                Some(t) => Some(t),
                None => {
                    return format!(
                        "Unknown goal type '{type_tok}' (expected CAMP, DEFEND, ATTACK, SNIPE, \
                         MOBILEMG42, MOBILEMORTAR, CALLARTILLERY, ARTILLERY_S, ARTILLERY_D, \
                         AIRSTRIKE, SMOKEBOMB, GRENADE, PLANTMINE, SWITCH, MOVER, PATROL, ROUTE, \
                         SATCHEL, TRIPMINE, MOUNT, or ESCORT).\n"
                    );
                }
            }
        };

        let default_pos = caller.default_origin();
        let (explicit_name, pos) = match args.argc() {
            3 => (None, default_pos),
            4 => (Some(args.argv(3).to_owned()), default_pos),
            6 => {
                if let Some(p) = parse_vec3_tokens(args.argv(3), args.argv(4), args.argv(5)) {
                    (None, p)
                } else {
                    return "Usage: bot goal_create <type> [name] [x y z]\n".to_owned();
                }
            }
            7 => {
                let Some(p) = parse_vec3_tokens(args.argv(4), args.argv(5), args.argv(6)) else {
                    return "Invalid coordinates for goal_create (expected finite x y z).\n"
                        .to_owned();
                };
                (Some(args.argv(3).to_owned()), p)
            }
            _ => return "Usage: bot goal_create <type> [name] [x y z]\n".to_owned(),
        };

        if !is_valid_world_pos(pos) {
            return "Coordinates out of valid world bounds.\n".to_owned();
        }

        let goals = self
            .bot_runtime
            .classic_goals
            .get_or_insert_with(ClassicMapGoals::default);

        let prefix = if is_escort {
            "ESCORT".to_owned()
        } else {
            type_tok.trim().to_ascii_uppercase()
        };
        let raw_name = match explicit_name {
            Some(n) => n,
            None => {
                let mut idx = goals.goals.len() + 1;
                loop {
                    let candidate = format!("{prefix}_{idx}");
                    let exists = goals
                        .goals
                        .iter()
                        .any(|g| g.name.eq_ignore_ascii_case(&candidate))
                        || goals.routes.node(&candidate).is_some();
                    if !exists {
                        break candidate;
                    }
                    idx += 1;
                }
            }
        };
        let name = match validate_goal_name(&raw_name) {
            Ok(n) => n,
            Err(err) => return format!("Invalid goal name: {err}\n"),
        };

        if parsed_type == Some(OmniBotGoalType::Route) {
            let node = RouteNode::new(name.clone(), pos);
            if !goals.routes.add_node(node) {
                return format!("Failed to add route node '{name}' (route table full).\n");
            }
            if !self
                .bot_runtime
                .active_script_summary
                .loaded_route_nodes
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&name))
            {
                self.bot_runtime
                    .active_script_summary
                    .loaded_route_nodes
                    .push(name.clone());
            }
            return format!(
                "Created ROUTE node '{name}' at ({:.1}, {:.1}, {:.1}).\n",
                pos.x, pos.y, pos.z
            );
        }

        if goals
            .goals
            .iter()
            .any(|g| g.name.eq_ignore_ascii_case(&name))
        {
            return format!("Goal '{name}' already exists.\n");
        }

        let goal = if is_escort {
            ClassicGoal::new(
                blackboard_goal_id(&format!("authored:{name}")),
                name.clone(),
                pos,
                0.75,
                GoalSlotCaps::new(2, 2),
                ClassicGoalKind::Escort {
                    escort_team: BotTeam::Allies,
                    offsets: vec![Vec3::new(-96.0, 0.0, 0.0)],
                    vehicle_pos: pos,
                    vehicle_yaw_deg: 0.0,
                    active_escort: true,
                },
            )
        } else {
            build_authored_goal(
                parsed_type.expect("non-escort parsed goal type"),
                name.clone(),
                pos,
            )
        };
        let kind_label = goal_kind_label(&goal.kind);
        let prio = goal.base_priority;
        goals.roam_anchors.push(pos);
        goals.add_goal(goal);
        goals.configure_blackboard_caps(&mut self.bot_runtime.blackboard);
        format!(
            "Created goal '{name}' ({kind_label}) at ({:.1}, {:.1}, {:.1}) priority={prio:.2}.\n",
            pos.x, pos.y, pos.z
        )
    }

    pub(super) fn handle_goal_edit(&mut self, args: &CmdArgs, caller: BotCommandCaller) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 5 {
            return "Usage: bot goal_edit <name> <priority|radius|stance|team|mincamptime|\
                    maxcamptime|role|enabled|maxusers|tag|class|pos> <val>\n"
                .to_owned();
        }
        let target_name = args.argv(2);
        let prop = args.argv(3).trim().to_ascii_lowercase();
        let val = args.args_from(4);
        let val_trimmed = val.trim();

        let Some(goals) = self.bot_runtime.classic_goals.as_mut() else {
            return "No classic map goals loaded.\n".to_owned();
        };
        let Some(goal_idx) = goals
            .goals
            .iter()
            .position(|g| g.name.eq_ignore_ascii_case(target_name))
        else {
            return format!("Goal '{target_name}' not found.\n");
        };

        if prop == "tag" || prop == "name" {
            let new_name = match validate_goal_name(val_trimmed) {
                Ok(n) => n,
                Err(err) => return format!("Invalid tag/name: {err}\n"),
            };
            let duplicate = goals
                .goals
                .iter()
                .enumerate()
                .any(|(i, g)| i != goal_idx && g.name.eq_ignore_ascii_case(&new_name));
            if duplicate {
                return format!("Goal '{new_name}' already exists.\n");
            }
            let old_name = std::mem::replace(&mut goals.goals[goal_idx].name, new_name.clone());
            return format!("Renamed goal '{old_name}' to '{new_name}'.\n");
        }

        let goal = &mut goals.goals[goal_idx];
        let canonical_name = goal.name.clone();
        let mut refresh_caps = false;

        let msg = match prop.as_str() {
            "priority" => {
                let Ok(p) = val_trimmed.parse::<f32>() else {
                    return "Invalid priority (expected float 0.0..=2.0).\n".to_owned();
                };
                if !p.is_finite() {
                    return "Invalid priority (must be finite).\n".to_owned();
                }
                let clamped = p.clamp(0.0, 2.0);
                goal.base_priority = clamped;
                goal.props.team_priority = [None, None];
                format!("Goal '{canonical_name}' priority set to {clamped:.2}.\n")
            }
            "radius" => {
                let Ok(r) = val_trimmed.parse::<f32>() else {
                    return "Invalid radius (expected float 8.0..=1024.0).\n".to_owned();
                };
                if !r.is_finite() {
                    return "Invalid radius (must be finite).\n".to_owned();
                }
                let clamped = r.clamp(8.0, 1_024.0);
                goal.props.radius = clamped;
                if let ClassicGoalKind::PlantMine { mine_radius, .. } = &mut goal.kind {
                    *mine_radius = clamped.clamp(24.0, 512.0);
                }
                format!("Goal '{canonical_name}' radius set to {clamped:.1}.\n")
            }
            "stance" => {
                let Some(stance) = GoalStance::parse(val_trimmed) else {
                    return format!(
                        "Invalid stance '{val_trimmed}' (expected stand, crouch, or prone).\n"
                    );
                };
                goal.props.stance = stance;
                format!(
                    "Goal '{canonical_name}' stance set to {}.\n",
                    goal_stance_str(stance)
                )
            }
            "team" => {
                let Some(mask) = GoalTeamMask::parse(val_trimmed) else {
                    return format!(
                        "Invalid team '{val_trimmed}' (expected axis, allies, or both).\n"
                    );
                };
                apply_team_mask_to_goal(goal, mask);
                format!(
                    "Goal '{canonical_name}' team set to {}.\n",
                    goal_team_str(goal)
                )
            }
            "mincamptime" => {
                let Ok(secs) = val_trimmed.parse::<f32>() else {
                    return "Invalid mincamptime (expected seconds >= 0.0).\n".to_owned();
                };
                if !secs.is_finite() || secs < 0.0 {
                    return "Invalid mincamptime (must be finite and >= 0.0).\n".to_owned();
                }
                let ms = (secs * 1_000.0).round().clamp(0.0, 120_000.0) as u32;
                goal.props.min_camp_time_ms = ms;
                if goal.props.max_camp_time_ms > 0 && goal.props.max_camp_time_ms < ms {
                    goal.props.max_camp_time_ms = ms;
                }
                format!(
                    "Goal '{canonical_name}' mincamptime set to {:.2}s.\n",
                    (ms as f32) / 1_000.0
                )
            }
            "maxcamptime" => {
                let Ok(secs) = val_trimmed.parse::<f32>() else {
                    return "Invalid maxcamptime (expected seconds >= 0.0).\n".to_owned();
                };
                if !secs.is_finite() || secs < 0.0 {
                    return "Invalid maxcamptime (must be finite and >= 0.0).\n".to_owned();
                }
                let ms = (secs * 1_000.0).round().clamp(0.0, 120_000.0) as u32;
                goal.props.max_camp_time_ms = ms;
                format!(
                    "Goal '{canonical_name}' maxcamptime set to {:.2}s.\n",
                    (ms as f32) / 1_000.0
                )
            }
            "role" => {
                let Some(mask) = parse_role_mask_expr(val_trimmed) else {
                    return format!(
                        "Invalid role '{val_trimmed}' (expected NONE or Omni-Bot ROLE.* names).\n"
                    );
                };
                goal.props.role_mask = mask;
                format!(
                    "Goal '{canonical_name}' role set to {}.\n",
                    format_role_mask(mask)
                )
            }
            "enabled" => {
                let Some(enabled) = parse_bool_toggle(val_trimmed) else {
                    return format!("Invalid enabled value '{val_trimmed}' (expected 0 or 1).\n");
                };
                goal.active = enabled;
                if !enabled {
                    goal.props.team_available = [false, false];
                } else if !goal.props.any_team_available() {
                    goal.props.team_available = [true, true];
                }
                format!(
                    "Goal '{canonical_name}' enabled set to {}.\n",
                    u8::from(enabled)
                )
            }
            "maxusers" => {
                let Ok(n) = val_trimmed.parse::<usize>() else {
                    return "Invalid maxusers (expected integer 1..=16).\n".to_owned();
                };
                let clamped = n.clamp(1, 16);
                goal.slot_caps = GoalSlotCaps::new(clamped, clamped);
                refresh_caps = true;
                format!("Goal '{canonical_name}' maxusers set to {clamped}.\n")
            }
            "class" => {
                if val_trimmed.eq_ignore_ascii_case("any")
                    || val_trimmed.eq_ignore_ascii_case("all")
                    || val_trimmed.eq_ignore_ascii_case("none")
                {
                    goal.props.set_class_allowlist(GoalTeamMask::Both, &[]);
                    format!("Goal '{canonical_name}' class restriction cleared.\n")
                } else {
                    let mut classes = Vec::new();
                    for tok in val_trimmed.split(['|', ',']) {
                        let Some(cls) = BotClass::parse(tok.trim()) else {
                            return format!("Unknown class '{tok}'.\n");
                        };
                        if !classes.contains(&cls) {
                            classes.push(cls);
                        }
                    }
                    goal.props.set_class_allowlist(GoalTeamMask::Both, &classes);
                    format!("Goal '{canonical_name}' classes set to {classes:?}.\n")
                }
            }
            "pos" => {
                if args.argc() < 7 {
                    return "Usage: bot goal_edit <name> pos <x> <y> <z>\n".to_owned();
                }
                let Some(p) = parse_vec3_tokens(args.argv(4), args.argv(5), args.argv(6)) else {
                    return "Invalid coordinates for pos.\n".to_owned();
                };
                if !is_valid_world_pos(p) {
                    return "Coordinates out of valid world bounds.\n".to_owned();
                }
                goal.pos = p;
                format!(
                    "Goal '{canonical_name}' pos set to ({:.1}, {:.1}, {:.1}).\n",
                    p.x, p.y, p.z
                )
            }
            other => {
                return format!(
                    "Unknown goal property '{other}' (expected priority, radius, stance, team, \
                     mincamptime, maxcamptime, role, enabled, maxusers, tag, class, pos).\n"
                );
            }
        };

        if refresh_caps && let Some(g) = self.bot_runtime.classic_goals.as_ref() {
            g.configure_blackboard_caps(&mut self.bot_runtime.blackboard);
        }
        msg
    }

    pub(super) fn handle_goal_addaim(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 3 {
            return "Usage: bot goal_addaim <name> [x y z]\n".to_owned();
        }
        let target_name = args.argv(2);
        let raw_dir = if args.argc() >= 6 {
            let Some(v) = parse_vec3_tokens(args.argv(3), args.argv(4), args.argv(5)) else {
                return "Invalid aim vector (expected finite x y z).\n".to_owned();
            };
            v
        } else if args.argc() == 3 {
            caller.default_aim_dir()
        } else {
            return "Usage: bot goal_addaim <name> [x y z]\n".to_owned();
        };

        if raw_dir.length_squared() <= 1e-6 {
            return "Aim vector cannot be zero.\n".to_owned();
        }
        let dir = raw_dir.normalize();

        let Some(goals) = self.bot_runtime.classic_goals.as_mut() else {
            return "No classic map goals loaded.\n".to_owned();
        };
        let Some(goal) = goals
            .goals
            .iter_mut()
            .find(|g| g.name.eq_ignore_ascii_case(target_name))
        else {
            return format!("Goal '{target_name}' not found.\n");
        };

        if goal.props.aim_vectors.len() >= MAX_GM_AIM_VECTORS {
            return format!(
                "Goal '{}' already has maximum aim vectors ({MAX_GM_AIM_VECTORS}).\n",
                goal.name
            );
        }
        goal.props.aim_vectors.push(dir);
        if let ClassicGoalKind::TacticalSpot { aim_dir, .. } = &mut goal.kind {
            *aim_dir = Some(dir);
        } else if let ClassicGoalKind::MobileMortar { target_vectors, .. } = &mut goal.kind {
            target_vectors.push(dir);
        }
        let idx = goal.props.aim_vectors.len();
        format!(
            "Added aim vector #{idx} ({:.3}, {:.3}, {:.3}) to goal '{}'.\n",
            dir.x, dir.y, dir.z, goal.name
        )
    }

    pub(super) fn handle_goal_delete(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 3 {
            return "Usage: bot goal_delete <name>\n".to_owned();
        }
        let target_name = args.argv(2);
        let removed = if let Some(goals) = self.bot_runtime.classic_goals.as_mut() {
            goals
                .goals
                .iter()
                .position(|g| g.name.eq_ignore_ascii_case(target_name))
                .map(|idx| goals.goals.remove(idx))
        } else {
            return "No classic map goals loaded.\n".to_owned();
        };
        let Some(goal) = removed else {
            return format!("Goal '{target_name}' not found.\n");
        };
        self.bot_runtime.clear_bot_goal_decisions(Some(goal.id));
        format!("Deleted goal '{}'.\n", goal.name)
    }

    pub(super) fn handle_goal_list(&mut self, args: &CmdArgs, caller: BotCommandCaller) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        let pattern = if args.argc() >= 3 { args.argv(2) } else { "*" };
        self.format_goals_table(pattern)
    }

    pub(super) fn handle_goal_save(&mut self, args: &CmdArgs, caller: BotCommandCaller) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        let raw_map = if args.argc() >= 3 {
            args.argv(2).to_owned()
        } else {
            self.state.world.map_name.clone()
        };
        let (stem, target_path) = match self.resolve_safe_maps_write_path(&raw_map, ".bot.toml") {
            Ok(pair) => pair,
            Err(err) => return format!("Failed to save goals: {err}\n"),
        };

        let goals_slice: &[ClassicGoal] = self
            .bot_runtime
            .classic_goals
            .as_ref()
            .map_or(&[], |g| g.goals.as_slice());
        let saved_count = goals_slice
            .iter()
            .filter(|g| g.entity_index.is_none())
            .count();
        let toml_text = serialize_goals_to_bot_toml(&stem, goals_slice);
        if let Err(err) = write_text_atomic(&target_path, &toml_text) {
            return format!("Failed to save goals: {err}\n");
        }
        self.bot_runtime.active_script_summary.bot_toml_path =
            Some(target_path.to_string_lossy().into_owned());
        self.bot_runtime.active_script_summary.bot_toml_spots = saved_count;
        format!(
            "Saved {saved_count} authored goal(s) for '{stem}' to {}.\n",
            target_path.display()
        )
    }

    pub(super) fn handle_nav_rebake(&mut self, caller: BotCommandCaller) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        let map_name = self.state.world.map_name.clone();
        if map_name.trim().is_empty() {
            return "Cannot rebake navmesh: no active map loaded.\n".to_owned();
        }
        let fs_homepath = self.state.config.fs_homepath.clone();
        let (nav, cache_path) =
            match self
                .bot_runtime
                .rebake_navmesh_from_vfs(&self.state.vfs, &fs_homepath, &map_name)
            {
                Ok(res) => res,
                Err(err) => return format!("Failed to rebake navmesh: {err}\n"),
            };
        let tiles = nav.tiles.len();
        let polys = nav.total_polys();
        self.set_navmesh(Some(nav));
        let custom_links = self.load_and_apply_navlinks_override(&map_name);
        let total_offmesh = self
            .state
            .world
            .navmesh()
            .map_or(0, |n| n.offmesh_links.len());
        let cache_note = cache_path.map_or_else(
            || "no disk cache".to_owned(),
            |p| format!("cached to {}", p.display()),
        );
        format!(
            "Re-baked navmesh for '{map_name}': {tiles} tile(s), {polys} poly(s), \
             {total_offmesh} off-mesh link(s) ({custom_links} custom override(s)) [{cache_note}].\n"
        )
    }

    pub(super) fn handle_nav_link_add(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 9 {
            return "Usage: bot nav_link_add <ladder|jump|drop|teleport> <x1 y1 z1> <x2 y2 z2> \
                    [bidir]\n"
                .to_owned();
        }
        let Some((area_flags, kind_label, default_bidir)) = parse_nav_link_kind(args.argv(2))
        else {
            return format!(
                "Unknown nav link kind '{}' (expected ladder, jump, drop, or teleport).\n",
                args.argv(2)
            );
        };
        let Some(start) = parse_vec3_tokens(args.argv(3), args.argv(4), args.argv(5)) else {
            return "Invalid start coordinates (expected finite x1 y1 z1).\n".to_owned();
        };
        let Some(end) = parse_vec3_tokens(args.argv(6), args.argv(7), args.argv(8)) else {
            return "Invalid end coordinates (expected finite x2 y2 z2).\n".to_owned();
        };
        if !is_valid_world_pos(start) || !is_valid_world_pos(end) {
            return "Off-mesh link coordinates out of valid world bounds.\n".to_owned();
        }
        if start.distance_squared(end) <= 1.0 {
            return "Off-mesh link start and end points must be distinct.\n".to_owned();
        }
        let bidirectional = if args.argc() >= 10 {
            let tok = args.argv(9).trim();
            if tok.eq_ignore_ascii_case("bidir") || tok.eq_ignore_ascii_case("both") {
                true
            } else if tok.eq_ignore_ascii_case("unidir") || tok.eq_ignore_ascii_case("oneway") {
                false
            } else {
                let Some(b) = parse_bool_toggle(tok) else {
                    return format!("Invalid bidirectional flag '{tok}' (expected 0 or 1).\n");
                };
                b
            }
        } else {
            default_bidir
        };

        let Some(mut nav) = self.state.world.navmesh().cloned() else {
            return "No active navmesh loaded (run 'bot nav_rebake' first).\n".to_owned();
        };
        if nav.offmesh_links.len() >= MAX_NAV_OFFMESH_LINKS {
            return format!(
                "Navmesh already at maximum off-mesh link cap ({MAX_NAV_OFFMESH_LINKS}).\n"
            );
        }

        let start_poly = nav
            .find_nearest_poly(start, DEFAULT_NAV_SNAP_DISTANCE)
            .map(|(p, _, _)| p);
        let end_poly = nav
            .find_nearest_poly(end, DEFAULT_NAV_SNAP_DISTANCE)
            .map(|(p, _, _)| p);
        let new_idx = nav.offmesh_links.len();
        nav.offmesh_links.push(NavOffMeshLink {
            start,
            end,
            radius: 32.0,
            area_flags,
            bidirectional,
            start_poly,
            end_poly,
        });
        let persist_note = self.persist_navlinks_if_possible(&nav.offmesh_links);
        self.set_navmesh(Some(nav));
        self.bot_runtime.invalidate_nav_caches();

        format!(
            "Added off-mesh {kind_label} link #{new_idx} ({:.1},{:.1},{:.1}) -> \
             ({:.1},{:.1},{:.1}) bidir={}{persist_note}.\n",
            start.x,
            start.y,
            start.z,
            end.x,
            end.y,
            end.z,
            u8::from(bidirectional),
        )
    }

    pub(super) fn handle_nav_link_remove(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 3 {
            return "Usage: bot nav_link_remove <index>\n".to_owned();
        }
        let Ok(index) = args.argv(2).trim().parse::<usize>() else {
            return format!("Invalid off-mesh link index '{}'.\n", args.argv(2));
        };
        let Some(mut nav) = self.state.world.navmesh().cloned() else {
            return "No active navmesh loaded.\n".to_owned();
        };
        if index >= nav.offmesh_links.len() {
            return format!(
                "Off-mesh link index {index} out of range (count={}).\n",
                nav.offmesh_links.len()
            );
        }
        nav.offmesh_links.remove(index);
        let remaining = nav.offmesh_links.len();
        let persist_note = self.persist_navlinks_if_possible(&nav.offmesh_links);
        self.set_navmesh(Some(nav));
        self.bot_runtime.invalidate_nav_caches();
        format!("Removed off-mesh link #{index} ({remaining} remaining){persist_note}.\n")
    }

    fn persist_navlinks_if_possible(&mut self, links: &[NavOffMeshLink]) -> String {
        let map_name = self.state.world.map_name.clone();
        let Ok((stem, path)) = self.resolve_safe_maps_write_path(&map_name, ".navlinks.toml")
        else {
            return String::new();
        };
        let toml = serialize_navlinks_toml(&stem, links);
        match write_text_atomic(&path, &toml) {
            Ok(()) => {
                self.bot_runtime
                    .active_script_summary
                    .navlinks_override_path = Some(path.to_string_lossy().into_owned());
                self.bot_runtime
                    .active_script_summary
                    .navlinks_override_count = links.len();
                format!(" (saved to {})", path.display())
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "failed to persist .navlinks.toml");
                String::new()
            }
        }
    }

    /// Format a filtered goal table shared by `bot show_goals` and `bot goal_list`.
    pub(super) fn format_goals_table(&self, pattern: &str) -> String {
        let Some(goals) = self.bot_runtime.classic_goals.as_ref() else {
            if self.territory_engine.is_some() {
                return "Territory mode active (no classic map goals table).\n".to_owned();
            }
            return "No classic map goals loaded.\n".to_owned();
        };
        let mut out = String::new();
        let mut matched = 0usize;
        for goal in &goals.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            matched += 1;
            let teams = match (
                goal.props.is_available_for(BotTeam::Axis),
                goal.props.is_available_for(BotTeam::Allies),
            ) {
                (true, true) => "AX+AL",
                (true, false) => "AX",
                (false, true) => "AL",
                (false, false) => "OFF",
            };
            let _ = writeln!(
                out,
                "  {:<28} type={:<13} active={} team={:<5} prio={:.2} pos=({:.0},{:.0},{:.0}) \
                 rad={:.0} stance={} aims={} maxu={} role={}",
                goal.name,
                goal_kind_label(&goal.kind),
                u8::from(goal.active),
                teams,
                goal.base_priority,
                goal.pos.x,
                goal.pos.y,
                goal.pos.z,
                goal.props.radius,
                goal_stance_str(goal.props.stance),
                goal.props.aim_vectors.len(),
                goal.slot_caps.max_in_use,
                format_role_mask(goal.props.role_mask),
            );
        }
        let header = format!(
            "Goals: showing {matched}/{} (pattern='{pattern}')\n",
            goals.goals.len()
        );
        format!("{header}{out}")
    }
}

/// Convert caller view angles `[pitch, yaw, roll]` to a unit forward vector in id Tech 3 Z-up.
pub(super) fn forward_dir_from_angles(view_angles: Vec3) -> Vec3 {
    let (fwd, _, _) = angle_vectors(view_angles);
    if fwd.is_finite() && fwd.length_squared() > 1e-6 {
        let n = fwd.normalize();
        Vec3::new(
            if n.x.abs() < 1e-6 { 0.0 } else { n.x },
            if n.y.abs() < 1e-6 { 0.0 } else { n.y },
            if n.z.abs() < 1e-6 { 0.0 } else { n.z },
        )
    } else {
        Vec3::X
    }
}
