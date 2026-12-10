//! Omni-Bot `.way` + `<map>_goals.gm` -> human-editable ETGold `.bot.toml` converter
//! (`etgold-modkit import-omnibot`).
//!
//! Pure Rust (Bevy-free), preserving native id Tech 3 right-handed **Z-up** coordinates.
//! Generated `.bot.toml` files emit standard `[[spot]]` blocks directly compatible with
//! `etgold-server`'s `ClassicBotHints::parse_toml`, alongside optional `[[route]]`,
//! `[[way_link]]`, and `[[way_gate]]` tables documenting imported routes and special `.way`
//! traversals.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use etgold_bsp::EGW_HARD_COORD_BOUND;
use etgold_nav::way::{MAX_WAY_BYTES, WayGraph, way_flags};
use glam::Vec3;

use crate::{ModkitError, io_err};

/// Hard upper bound on a `_goals.gm` input file read by `import-omnibot` (4 MiB).
const MAX_GOALS_GM_INPUT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_GM_TOKENS: usize = 250_000;
const MAX_GM_DEPTH: usize = 24;
const MAX_EXPORT_SPOTS: usize = 256;
const MAX_EXPORT_ROUTES: usize = 512;
const MAX_EXPORT_WAY_LINKS: usize = 512;
const MAX_EXPORT_WAY_GATES: usize = 256;

/// Summary metrics returned by [`import_omnibot_files`] and [`convert_omnibot_to_bot_toml`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmniBotImportReport {
    /// Output `.bot.toml` path (empty when converted in memory).
    pub out_path: PathBuf,
    /// Derived map stem (e.g., `"oasis"`).
    pub map_name: String,
    /// Number of `[[spot]]` entries emitted.
    pub spot_count: usize,
    /// Number of `[[route]]` entries emitted.
    pub route_count: usize,
    /// Total waypoints read from the `.way` input (`0` if omitted).
    pub way_waypoint_count: usize,
    /// Number of special `[[way_link]]` entries emitted.
    pub way_link_count: usize,
    /// Number of dynamic `[[way_gate]]` entries emitted.
    pub way_gate_count: usize,
}

/// Convert an optional decoded [`WayGraph`] and optional `<map>_goals.gm` script into a clean,
/// human-editable ETGold `.bot.toml` document.
///
/// # Errors
/// Returns [`ModkitError::Content`] if neither input is provided or `_goals.gm` exceeds limits.
pub fn convert_omnibot_to_bot_toml(
    map_name: &str,
    way: Option<&WayGraph>,
    goals_gm_text: Option<&str>,
) -> Result<(String, OmniBotImportReport), ModkitError> {
    if way.is_none() && goals_gm_text.is_none() {
        return Err(ModkitError::Content(
            "import-omnibot requires at least one --way or --goals input".to_owned(),
        ));
    }

    let parsed_gm = match goals_gm_text {
        Some(text) => parse_gm_for_toml(text)?,
        None => ParsedGmToml::default(),
    };

    let resolved_map = if !map_name.trim().is_empty() {
        map_name.trim().to_owned()
    } else if let Some(ref m) = parsed_gm.map_name {
        m.clone()
    } else {
        "custom_map".to_owned()
    };

    let mut out = String::new();
    let _ = writeln!(
        out,
        "# ETGold bot hints imported from Omni-Bot assets for '{resolved_map}'"
    );
    let _ = writeln!(
        out,
        "# Coordinates are native id Tech 3 right-handed Z-up Quake units."
    );
    if let Some(w) = way {
        let _ = writeln!(
            out,
            "# Source .way: version {}, {} waypoints{}",
            w.version,
            w.waypoints.len(),
            if w.comments.is_empty() {
                String::new()
            } else {
                format!(" ({})", w.comments.replace(['\r', '\n'], " "))
            }
        );
    }
    out.push('\n');

    let mut spot_count = 0usize;
    for spot in parsed_gm.spots.iter().take(MAX_EXPORT_SPOTS) {
        spot_count += 1;
        out.push_str("[[spot]]\n");
        let _ = writeln!(out, "name = \"{}\"", escape_toml_string(&spot.name));
        let _ = writeln!(out, "kind = \"{}\"", spot.hint_kind);
        let _ = writeln!(out, "team = \"{}\"", spot.team);
        let _ = writeln!(
            out,
            "pos = [{:.2}, {:.2}, {:.2}]",
            spot.pos.x, spot.pos.y, spot.pos.z
        );
        if let Some(aim) = spot.aim {
            let _ = writeln!(out, "aim = [{:.4}, {:.4}, {:.4}]", aim.x, aim.y, aim.z);
        }
        if let Some(class) = spot.class {
            let _ = writeln!(out, "class = \"{class}\"");
        }
        let _ = writeln!(out, "priority = {:.2}", spot.priority);
        let _ = writeln!(out, "max_users = {}", spot.max_users);
        let _ = writeln!(out, "goal_type = \"{}\"", spot.goal_type);
        if let Some(ref tag) = spot.tag_name {
            let _ = writeln!(out, "tag_name = \"{}\"", escape_toml_string(tag));
        }
        if let Some(stance) = spot.stance {
            let _ = writeln!(out, "stance = \"{stance}\"");
        }
        if let Some(radius) = spot.radius {
            let _ = writeln!(out, "radius = {:.1}", radius);
        }
        if spot.min_camp_time_s > 0.0 || spot.max_camp_time_s > 0.0 {
            let _ = writeln!(out, "min_camp_time = {:.1}", spot.min_camp_time_s);
            let _ = writeln!(out, "max_camp_time = {:.1}", spot.max_camp_time_s);
        }
        if let Some(bonus) = spot.role_priority_bonus {
            let _ = writeln!(out, "role_priority_bonus = {:.2}", bonus);
        }
        out.push('\n');
    }

    let mut route_count = 0usize;
    for route in parsed_gm.routes.iter().take(MAX_EXPORT_ROUTES) {
        route_count += 1;
        out.push_str("[[route]]\n");
        let _ = writeln!(out, "name = \"{}\"", escape_toml_string(&route.name));
        let _ = writeln!(
            out,
            "pos = [{:.2}, {:.2}, {:.2}]",
            route.pos.x, route.pos.y, route.pos.z
        );
        let _ = writeln!(out, "radius = {:.1}", route.radius);
        out.push('\n');
    }

    let mut way_link_count = 0usize;
    let mut way_gate_count = 0usize;
    let way_waypoint_count = way.map_or(0, |w| w.waypoints.len());
    if let Some(w) = way {
        let mut visited_bidir: BTreeSet<(usize, usize)> = BTreeSet::new();
        for (src_idx, src) in w.waypoints.iter().enumerate() {
            for conn in &src.connections {
                if way_link_count >= MAX_EXPORT_WAY_LINKS {
                    break;
                }
                let dst_idx = conn.target_index as usize;
                let Some(dst) = w.waypoints.get(dst_idx) else {
                    continue;
                };
                if dst_idx == src_idx {
                    continue;
                }
                let combined = src.flags | dst.flags | u64::from(conn.flags);
                let has_pt = src.properties.contains_key("paththrough")
                    || dst.properties.contains_key("paththrough");
                let special_mask = way_flags::JUMP
                    | way_flags::DOUBLEJUMP
                    | way_flags::CLIMB
                    | way_flags::TELEPORT
                    | way_flags::PATHTHROUGH
                    | way_flags::DOOR
                    | way_flags::BLOCKABLE
                    | way_flags::TEAM1
                    | way_flags::TEAM2;
                if (combined & special_mask) == 0 && !has_pt {
                    continue;
                }
                let reverse_exists = dst
                    .connections
                    .iter()
                    .any(|c| c.target_index as usize == src_idx);
                let one_way = (combined
                    & (way_flags::TELEPORT
                        | way_flags::JUMP
                        | way_flags::DOUBLEJUMP
                        | way_flags::JUMP_LOW))
                    != 0;
                let bidirectional = !one_way && reverse_exists;
                if bidirectional {
                    let pair = if src_idx < dst_idx {
                        (src_idx, dst_idx)
                    } else {
                        (dst_idx, src_idx)
                    };
                    if !visited_bidir.insert(pair) {
                        continue;
                    }
                }
                let flags = way_flags::to_names(combined);
                way_link_count += 1;
                out.push_str("[[way_link]]\n");
                let _ = writeln!(
                    out,
                    "start = [{:.2}, {:.2}, {:.2}]",
                    src.position.x, src.position.y, src.position.z
                );
                let _ = writeln!(
                    out,
                    "end = [{:.2}, {:.2}, {:.2}]",
                    dst.position.x, dst.position.y, dst.position.z
                );
                let _ = writeln!(out, "bidirectional = {bidirectional}");
                let _ = writeln!(out, "flags = [{}]", format_toml_string_list(&flags));
                if let Some(pt) = src
                    .properties
                    .get("paththrough")
                    .or_else(|| dst.properties.get("paththrough"))
                {
                    let _ = writeln!(out, "paththrough = \"{}\"", escape_toml_string(pt));
                }
                out.push('\n');
            }
        }

        let gate_mask = way_flags::BLOCKABLE
            | way_flags::CLOSED
            | way_flags::TEAM1
            | way_flags::TEAM2
            | way_flags::PATHTHROUGH;
        for wp in &w.waypoints {
            if way_gate_count >= MAX_EXPORT_WAY_GATES {
                break;
            }
            if (wp.flags & gate_mask) == 0 && !wp.properties.contains_key("paththrough") {
                continue;
            }
            let flags = way_flags::to_names(wp.flags);
            way_gate_count += 1;
            out.push_str("[[way_gate]]\n");
            let _ = writeln!(out, "uid = {}", wp.uid);
            if !wp.name.is_empty() {
                let _ = writeln!(out, "name = \"{}\"", escape_toml_string(&wp.name));
            }
            let _ = writeln!(
                out,
                "pos = [{:.2}, {:.2}, {:.2}]",
                wp.position.x, wp.position.y, wp.position.z
            );
            let _ = writeln!(out, "radius = {:.1}", wp.radius);
            let _ = writeln!(out, "flags = [{}]", format_toml_string_list(&flags));
            out.push('\n');
        }
    }

    let report = OmniBotImportReport {
        out_path: PathBuf::new(),
        map_name: resolved_map,
        spot_count,
        route_count,
        way_waypoint_count,
        way_link_count,
        way_gate_count,
    };
    Ok((out, report))
}

/// Read `.way` and/or `_goals.gm` files from disk, convert them into a clean `.bot.toml` file,
/// and write the result to `out_path` (defaulting to `<map>.bot.toml` next to the primary input).
///
/// # Errors
/// Returns [`ModkitError`] if reading, decoding, converting, or writing fails.
pub fn import_omnibot_files(
    way_path: Option<&Path>,
    goals_path: Option<&Path>,
    out_path: Option<&Path>,
) -> Result<OmniBotImportReport, ModkitError> {
    if way_path.is_none() && goals_path.is_none() {
        return Err(ModkitError::Content(
            "import-omnibot requires at least one .way or _goals.gm input file".to_owned(),
        ));
    }

    let way = if let Some(path) = way_path {
        let meta = fs::metadata(path).map_err(io_err(path))?;
        if !meta.is_file() {
            return Err(ModkitError::Content(format!(
                "'{}' is not a regular .way file",
                path.display()
            )));
        }
        if meta.len() > MAX_WAY_BYTES as u64 {
            return Err(ModkitError::Content(format!(
                "'{}' exceeds MAX_WAY_BYTES ({MAX_WAY_BYTES})",
                path.display()
            )));
        }
        let bytes = fs::read(path).map_err(io_err(path))?;
        Some(
            WayGraph::decode(&bytes)
                .map_err(|e| ModkitError::Content(format!("decode '{}': {e}", path.display())))?,
        )
    } else {
        None
    };

    let goals_text = if let Some(path) = goals_path {
        let meta = fs::metadata(path).map_err(io_err(path))?;
        if !meta.is_file() {
            return Err(ModkitError::Content(format!(
                "'{}' is not a regular _goals.gm file",
                path.display()
            )));
        }
        if meta.len() > MAX_GOALS_GM_INPUT_BYTES {
            return Err(ModkitError::Content(format!(
                "'{}' exceeds {MAX_GOALS_GM_INPUT_BYTES} bytes",
                path.display()
            )));
        }
        let raw = fs::read(path).map_err(io_err(path))?;
        Some(String::from_utf8_lossy(&raw).into_owned())
    } else {
        None
    };

    let primary = goals_path.or(way_path).expect("checked non-empty above");
    let derived_map = derive_map_stem(primary);
    let (toml_text, mut report) =
        convert_omnibot_to_bot_toml(&derived_map, way.as_ref(), goals_text.as_deref())?;

    let target_out = match out_path {
        Some(p) => p.to_owned(),
        None => {
            let parent = primary.parent().unwrap_or_else(|| Path::new("."));
            parent.join(format!("{}.bot.toml", report.map_name))
        }
    };
    if let Some(parent) = target_out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    fs::write(&target_out, toml_text.as_bytes()).map_err(io_err(&target_out))?;
    report.out_path = target_out;
    Ok(report)
}

fn derive_map_stem(path: &Path) -> String {
    let raw = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("custom_map")
        .trim();
    let lower = raw.to_ascii_lowercase();
    if lower.ends_with("_goals") && raw.len() > 6 {
        raw[..raw.len() - 6].to_owned()
    } else {
        raw.to_owned()
    }
}

fn escape_toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn format_toml_string_list(items: &[&str]) -> String {
    items
        .iter()
        .map(|s| format!("\"{}\"", escape_toml_string(s)))
        .collect::<Vec<_>>()
        .join(", ")
}

// --- Lightweight bounded _goals.gm extractor for TOML conversion ---

#[derive(Default)]
struct ParsedGmToml {
    map_name: Option<String>,
    spots: Vec<ImportedSpot>,
    routes: Vec<ImportedRoute>,
}

struct ImportedSpot {
    name: String,
    goal_type: &'static str,
    hint_kind: &'static str,
    team: &'static str,
    class: Option<&'static str>,
    pos: Vec3,
    aim: Option<Vec3>,
    priority: f32,
    max_users: usize,
    tag_name: Option<String>,
    stance: Option<&'static str>,
    radius: Option<f32>,
    min_camp_time_s: f32,
    max_camp_time_s: f32,
    role_priority_bonus: Option<f32>,
}

struct ImportedRoute {
    name: String,
    pos: Vec3,
    radius: f32,
}

#[derive(Debug, Clone)]
enum Tok {
    Ident(String),
    Str(String),
    Num(f32),
    Punct(char),
}

#[derive(Debug, Clone)]
enum Val {
    Num(f32),
    Str(String),
    Ident(String),
    Vec3(Vec3),
    Tbl(Tbl),
}

#[derive(Debug, Clone, Default)]
struct Tbl {
    named: Vec<(String, Val)>,
    positional: Vec<Val>,
}

impl Tbl {
    fn get_ci(&self, key: &str) -> Option<&Val> {
        self.named
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    fn all_values(&self) -> impl Iterator<Item = &Val> {
        self.positional
            .iter()
            .chain(self.named.iter().map(|(_, v)| v))
    }
}

fn parse_gm_for_toml(input: &str) -> Result<ParsedGmToml, ModkitError> {
    if input.len() as u64 > MAX_GOALS_GM_INPUT_BYTES {
        return Err(ModkitError::Content(format!(
            "_goals.gm payload exceeds {MAX_GOALS_GM_INPUT_BYTES} bytes"
        )));
    }
    let tokens = lex_gm(input)?;
    let mut pos = 0usize;
    let mut out = ParsedGmToml::default();

    while pos < tokens.len() {
        match &tokens[pos] {
            Tok::Ident(id) if id.eq_ignore_ascii_case("global") => {
                pos += 1;
            }
            Tok::Punct(';') => {
                pos += 1;
            }
            Tok::Punct('{') => {
                let tbl = parse_tbl(&tokens, &mut pos, 0)?;
                collect_gm_tbl(&tbl, &mut out);
            }
            Tok::Ident(_)
                if matches!(tokens.get(pos + 1), Some(Tok::Punct('=')))
                    && matches!(tokens.get(pos + 2), Some(Tok::Punct('{'))) =>
            {
                pos += 2;
                let tbl = parse_tbl(&tokens, &mut pos, 0)?;
                collect_gm_tbl(&tbl, &mut out);
            }
            _ => {
                pos += 1;
            }
        }
    }
    Ok(out)
}

fn collect_gm_tbl(tbl: &Tbl, out: &mut ParsedGmToml) {
    if let Some(Val::Str(m)) = tbl.get_ci("MapName") {
        out.map_name = Some(m.clone());
    }
    for (key, val) in &tbl.named {
        let Val::Tbl(sub) = val else {
            continue;
        };
        let raw_type = sub
            .get_ci("GoalType")
            .and_then(val_str)
            .unwrap_or(key.as_str());
        let Some((goal_type, hint_kind, default_class, default_prio)) =
            classify_gm_goal_for_toml(raw_type)
        else {
            continue;
        };
        let Some(pos) = sub.get_ci("Position").and_then(val_vec3) else {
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
            .and_then(val_num)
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
            Val::Vec3(vec) if vec.is_finite() && vec.length_squared() > 1e-6 => {
                Some(vec.normalize())
            }
            Val::Tbl(t) => t
                .all_values()
                .find_map(val_vec3)
                .filter(|vec| vec.is_finite() && vec.length_squared() > 1e-6)
                .map(Vec3::normalize),
            _ => None,
        });
        let team = infer_toml_team(key, sub.get_ci("Team").or_else(|| sub.get_ci("Teams")));
        let priority = sub
            .get_ci("Priority")
            .and_then(val_num)
            .unwrap_or(default_prio)
            .clamp(0.1, 1.5);
        let max_users = sub
            .get_ci("MaxUsers")
            .and_then(val_num)
            .map_or(1, |v| v.round().clamp(1.0, 8.0) as usize);
        let tag_name = sub.get_ci("TagName").and_then(val_str).map(str::to_owned);
        let stance = sub.get_ci("Stance").and_then(val_str).and_then(|s| {
            match s.trim().to_ascii_lowercase().as_str() {
                "stand" | "standing" => Some("stand"),
                "crouch" | "crouched" => Some("crouch"),
                "prone" | "lying" => Some("prone"),
                _ => None,
            }
        });
        let min_camp_time_s = sub
            .get_ci("MinCampTime")
            .and_then(val_num)
            .filter(|v| *v >= 0.0)
            .unwrap_or(0.0);
        let max_camp_time_s = sub
            .get_ci("MaxCampTime")
            .and_then(val_num)
            .filter(|v| *v >= 0.0)
            .unwrap_or(0.0);
        let role_priority_bonus = sub
            .get_ci("RolePriorityBonus")
            .and_then(val_num)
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
    if matched("ROUTE") {
        return Some(("ROUTE", "camp", None, 0.30));
    }
    if matched("ARTILLERY_S") {
        return Some(("ARTILLERY_S", "airstrike", Some("fieldops"), 0.50));
    }
    if matched("ARTILLERY_D") {
        return Some(("ARTILLERY_D", "airstrike", Some("fieldops"), 0.50));
    }
    if matched("CALLARTILLERY") {
        return Some(("CALLARTILLERY", "airstrike", Some("fieldops"), 0.70));
    }
    if matched("AIRSTRIKE") {
        return Some(("AIRSTRIKE", "airstrike", Some("fieldops"), 0.70));
    }
    if matched("MOBILEMORTAR") {
        return Some(("MOBILEMORTAR", "mortar", Some("soldier"), 0.65));
    }
    if matched("MOBILEMG42") {
        return Some(("MOBILEMG42", "defense", Some("soldier"), 0.65));
    }
    if matched("SNIPE") {
        return Some(("SNIPE", "snipe", Some("covertops"), 0.60));
    }
    if matched("SMOKEBOMB") {
        return Some(("SMOKEBOMB", "camp", Some("covertops"), 0.60));
    }
    if matched("PLANTMINE") {
        return Some(("PLANTMINE", "defense", Some("engineer"), 0.62));
    }
    if matched("DEFEND") {
        return Some(("DEFEND", "defense", None, 0.70));
    }
    if matched("ATTACK") {
        return Some(("ATTACK", "camp", None, 0.70));
    }
    if matched("CAMP") {
        return Some(("CAMP", "camp", None, 0.55));
    }
    if matched("GRENADE") {
        return Some(("GRENADE", "camp", None, 0.60));
    }
    if matched("SWITCH") {
        return Some(("SWITCH", "camp", None, 0.70));
    }
    if matched("MOVER") || matched("RIDE") {
        return Some(("MOVER", "camp", None, 0.65));
    }
    if matched("PATROL") {
        return Some(("PATROL", "defense", None, 0.50));
    }
    None
}

fn infer_toml_team(name: &str, explicit: Option<&Val>) -> &'static str {
    if let Some(v) = explicit {
        if let Some(s) = val_str(v) {
            let l = s.to_ascii_lowercase();
            if l.contains("axis") {
                return "axis";
            }
            if l.contains("allies") || l.contains("allied") {
                return "allies";
            }
        } else if let Some(n) = val_num(v) {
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

fn val_str(v: &Val) -> Option<&str> {
    match v {
        Val::Str(s) | Val::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

fn val_num(v: &Val) -> Option<f32> {
    match v {
        Val::Num(n) if n.is_finite() => Some(*n),
        _ => None,
    }
}

fn val_vec3(v: &Val) -> Option<Vec3> {
    match v {
        Val::Vec3(vec) if vec.is_finite() => Some(*vec),
        Val::Tbl(t) if t.positional.len() == 3 => Some(Vec3::new(
            val_num(&t.positional[0])?,
            val_num(&t.positional[1])?,
            val_num(&t.positional[2])?,
        )),
        _ => None,
    }
}

fn lex_gm(input: &str) -> Result<Vec<Tok>, ModkitError> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_whitespace() || b == 0 {
            pos += 1;
            continue;
        }
        if b == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'/' {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if b == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'*' {
            pos += 2;
            while pos + 1 < bytes.len() && !(bytes[pos] == b'*' && bytes[pos + 1] == b'/') {
                pos += 1;
            }
            pos = (pos + 2).min(bytes.len());
            continue;
        }
        if out.len() >= MAX_GM_TOKENS {
            return Err(ModkitError::Content(format!(
                "_goals.gm token count exceeds maximum ({MAX_GM_TOKENS})"
            )));
        }
        if b == b'"' {
            pos += 1;
            let mut s = String::new();
            while pos < bytes.len() {
                let c = bytes[pos];
                if c == b'\\' && pos + 1 < bytes.len() {
                    pos += 1;
                    if s.len() < 512 {
                        s.push(bytes[pos] as char);
                    }
                    pos += 1;
                    continue;
                }
                if c == b'"' {
                    pos += 1;
                    break;
                }
                if s.len() < 512 {
                    s.push(c as char);
                }
                pos += 1;
            }
            out.push(Tok::Str(s));
            continue;
        }
        if b.is_ascii_digit()
            || ((b == b'-' || b == b'+')
                && pos + 1 < bytes.len()
                && (bytes[pos + 1].is_ascii_digit() || bytes[pos + 1] == b'.'))
            || (b == b'.' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit())
        {
            let start = pos;
            pos += 1;
            while pos < bytes.len() {
                let c = bytes[pos];
                if c.is_ascii_digit() || c == b'.' || c == b'e' || c == b'E' {
                    pos += 1;
                } else if (c == b'+' || c == b'-')
                    && matches!(bytes.get(pos.saturating_sub(1)), Some(b'e' | b'E'))
                {
                    pos += 1;
                } else {
                    break;
                }
            }
            if let Ok(n) = input[start..pos].parse::<f32>()
                && n.is_finite()
            {
                out.push(Tok::Num(n));
            }
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = pos;
            pos += 1;
            while pos < bytes.len() {
                let c = bytes[pos];
                if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
                    pos += 1;
                } else {
                    break;
                }
            }
            out.push(Tok::Ident(input[start..pos].to_owned()));
            continue;
        }
        if matches!(
            b,
            b'{' | b'}' | b'[' | b']' | b'(' | b')' | b'=' | b',' | b';'
        ) {
            out.push(Tok::Punct(b as char));
            pos += 1;
            continue;
        }
        pos += 1;
    }
    Ok(out)
}

fn parse_tbl(tokens: &[Tok], pos: &mut usize, depth: usize) -> Result<Tbl, ModkitError> {
    if depth >= MAX_GM_DEPTH {
        return Err(ModkitError::Content(format!(
            "_goals.gm table nesting exceeds maximum ({MAX_GM_DEPTH})"
        )));
    }
    if !matches!(tokens.get(*pos), Some(Tok::Punct('{'))) {
        return Err(ModkitError::Content(
            "expected '{' in _goals.gm table".to_owned(),
        ));
    }
    *pos += 1;
    let mut tbl = Tbl::default();
    while *pos < tokens.len() {
        match tokens.get(*pos) {
            Some(Tok::Punct('}')) => {
                *pos += 1;
                return Ok(tbl);
            }
            Some(Tok::Punct(',' | ';')) => {
                *pos += 1;
            }
            Some(Tok::Punct('[')) => {
                *pos += 1;
                let key = match tokens.get(*pos) {
                    Some(Tok::Str(s)) | Some(Tok::Ident(s)) => {
                        *pos += 1;
                        s.clone()
                    }
                    Some(Tok::Num(n)) => {
                        *pos += 1;
                        format!("{}", *n as i64)
                    }
                    _ => String::new(),
                };
                if matches!(tokens.get(*pos), Some(Tok::Punct(']'))) {
                    *pos += 1;
                }
                if matches!(tokens.get(*pos), Some(Tok::Punct('='))) {
                    *pos += 1;
                    if let Some(v) = parse_val(tokens, pos, depth + 1)? {
                        if key.is_empty() {
                            tbl.positional.push(v);
                        } else {
                            tbl.named.push((key, v));
                        }
                    }
                }
            }
            _ if matches!(tokens.get(*pos + 1), Some(Tok::Punct('='))) => {
                let key = match tokens.get(*pos) {
                    Some(Tok::Ident(s)) | Some(Tok::Str(s)) => {
                        *pos += 1;
                        Some(s.clone())
                    }
                    Some(Tok::Num(n)) => {
                        *pos += 1;
                        Some(format!("{}", *n as i64))
                    }
                    _ => {
                        *pos += 1;
                        None
                    }
                };
                *pos += 1; // '='
                if let Some(v) = parse_val(tokens, pos, depth + 1)? {
                    if let Some(k) = key {
                        tbl.named.push((k, v));
                    } else {
                        tbl.positional.push(v);
                    }
                }
            }
            _ => {
                if let Some(v) = parse_val(tokens, pos, depth + 1)? {
                    tbl.positional.push(v);
                } else {
                    *pos += 1;
                }
            }
        }
    }
    Ok(tbl)
}

fn parse_val(tokens: &[Tok], pos: &mut usize, depth: usize) -> Result<Option<Val>, ModkitError> {
    if depth >= MAX_GM_DEPTH {
        return Err(ModkitError::Content(format!(
            "_goals.gm table nesting exceeds maximum ({MAX_GM_DEPTH})"
        )));
    }
    match tokens.get(*pos).cloned() {
        Some(Tok::Punct('{')) => Ok(Some(Val::Tbl(parse_tbl(tokens, pos, depth)?))),
        Some(Tok::Num(n)) => {
            *pos += 1;
            Ok(Some(Val::Num(n)))
        }
        Some(Tok::Str(s)) => {
            *pos += 1;
            Ok(Some(Val::Str(s)))
        }
        Some(Tok::Ident(id)) => {
            *pos += 1;
            if (id.eq_ignore_ascii_case("Vec3") || id.eq_ignore_ascii_case("Vector3"))
                && matches!(tokens.get(*pos), Some(Tok::Punct('(')))
            {
                *pos += 1;
                let mut coords = [0.0f32; 3];
                let mut n = 0usize;
                while *pos < tokens.len() && !matches!(tokens.get(*pos), Some(Tok::Punct(')'))) {
                    if let Some(Tok::Num(v)) = tokens.get(*pos)
                        && n < 3
                    {
                        coords[n] = *v;
                        n += 1;
                    }
                    *pos += 1;
                }
                if matches!(tokens.get(*pos), Some(Tok::Punct(')'))) {
                    *pos += 1;
                }
                return Ok((n == 3).then(|| Val::Vec3(Vec3::from_array(coords))));
            }
            if matches!(tokens.get(*pos), Some(Tok::Punct('('))) {
                *pos += 1;
                let mut paren = 1usize;
                while *pos < tokens.len() && paren > 0 {
                    match tokens.get(*pos) {
                        Some(Tok::Punct('(')) => paren += 1,
                        Some(Tok::Punct(')')) => paren -= 1,
                        _ => {}
                    }
                    *pos += 1;
                }
            }
            Ok(Some(Val::Ident(id)))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use etgold_nav::way::{WayConnection, WayWaypoint};

    use super::*;

    fn sample_way_for_import() -> WayGraph {
        let mut props = BTreeMap::new();
        props.insert("paththrough".to_owned(), "Navigation_PT:lift".to_owned());
        WayGraph {
            version: 9,
            comments: "Oasis 0.85".to_owned(),
            waypoints: vec![
                WayWaypoint {
                    uid: 1,
                    position: Vec3::new(100.0, 200.0, 32.0),
                    radius: 35.0,
                    facing: Vec3::X,
                    flags: way_flags::TEAM1 | way_flags::DOOR | way_flags::INFILTRATOR,
                    name: "axis_door".to_owned(),
                    properties: BTreeMap::new(),
                    connections: vec![WayConnection {
                        target_index: 1,
                        flags: way_flags::JUMP as u32,
                    }],
                },
                WayWaypoint {
                    uid: 2,
                    position: Vec3::new(220.0, 200.0, 96.0),
                    radius: 35.0,
                    facing: Vec3::Y,
                    flags: way_flags::BLOCKABLE | way_flags::PATHTHROUGH,
                    name: "lift_top".to_owned(),
                    properties: props,
                    connections: vec![],
                },
            ],
        }
    }

    const SAMPLE_GOALS_GM: &str = r#"
global _params =
{
    MapName = "oasis",
    CAMP_axis_wall =
    {
        GoalType = "CAMP",
        TagName = "Wall \"Overwatch\"",
        Position = Vec3(1200.0, -400.0, 128.0),
        Radius = 48.0,
        Stance = "crouch",
        MinCampTime = 10.0,
        MaxCampTime = 20.0,
        RolePriorityBonus = 0.30,
        AimVectors = { Vec3(1.0, 0.0, 0.0) },
    },
    SNIPE_allies_tower =
    {
        GoalType = "SNIPE",
        Position = Vec3(300.0, 500.0, 256.0),
        Stance = "prone",
        AimVectors = { Vec3(0.0, -1.0, 0.0) },
    },
    MOBILEMORTAR_allies_1 =
    {
        GoalType = "MOBILEMORTAR",
        Position = Vec3(-600.0, -800.0, 48.0),
        AimVectors = { Vec3(0.5, 0.5, 0.7) },
    },
    PLANTMINE_axis_road =
    {
        GoalType = "PLANTMINE",
        Position = Vec3(1600.0, 100.0, 32.0),
        Radius = 96.0,
    },
    ROUTE_west_flank =
    {
        GoalType = "ROUTE",
        Position = Vec3(-300.0, 200.0, 32.0),
        Radius = 80.0,
    },
};
"#;

    #[test]
    fn converts_way_and_goals_gm_to_valid_bot_toml() {
        let way = sample_way_for_import();
        let (toml_text, report) =
            convert_omnibot_to_bot_toml("oasis", Some(&way), Some(SAMPLE_GOALS_GM))
                .expect("convert omnibot");

        assert_eq!(report.map_name, "oasis");
        assert_eq!(report.spot_count, 4);
        assert_eq!(report.route_count, 1);
        assert_eq!(report.way_waypoint_count, 2);
        assert_eq!(report.way_link_count, 1);
        assert_eq!(report.way_gate_count, 2);

        // Verify output is 100% valid TOML with all expected sections.
        let value: toml::Value = toml::from_str(&toml_text).expect("valid TOML output");
        let spots = value
            .get("spot")
            .and_then(toml::Value::as_array)
            .expect("[[spot]] array");
        assert_eq!(spots.len(), 4);
        let routes = value
            .get("route")
            .and_then(toml::Value::as_array)
            .expect("[[route]] array");
        assert_eq!(routes.len(), 1);
        let way_links = value
            .get("way_link")
            .and_then(toml::Value::as_array)
            .expect("[[way_link]] array");
        assert_eq!(way_links.len(), 1);
        let way_gates = value
            .get("way_gate")
            .and_then(toml::Value::as_array)
            .expect("[[way_gate]] array");
        assert_eq!(way_gates.len(), 2);
    }

    #[test]
    fn import_omnibot_files_writes_bot_toml_and_derives_default_output_name() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "etgold_modkit_import_omnibot_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).expect("create temp dir");

        let way_path = tmp_dir.join("oasis.way");
        let goals_path = tmp_dir.join("oasis_goals.gm");
        let way_bytes = sample_way_for_import().encode().expect("encode way");
        fs::write(&way_path, &way_bytes).expect("write .way");
        fs::write(&goals_path, SAMPLE_GOALS_GM).expect("write _goals.gm");

        let report =
            import_omnibot_files(Some(&way_path), Some(&goals_path), None).expect("import files");
        assert_eq!(report.map_name, "oasis");
        assert_eq!(report.out_path, tmp_dir.join("oasis.bot.toml"));
        let written = fs::read_to_string(&report.out_path).expect("read written .bot.toml");
        let parsed: toml::Value = toml::from_str(&written).expect("written TOML parses");
        assert!(parsed.get("spot").is_some());

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
