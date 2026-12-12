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

use etgold_nav::goals_gm::MAX_GOALS_GM_BYTES;
use etgold_nav::way::{MAX_WAY_BYTES, WayGraph, way_flags};

use crate::{ModkitError, io_err};

mod goals;

use goals::{ParsedGmToml, parse_gm_for_toml};

/// Hard upper bound on a `_goals.gm` input file read by `import-omnibot` (4 MiB).
const MAX_GOALS_GM_INPUT_BYTES: u64 = MAX_GOALS_GM_BYTES as u64;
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

#[cfg(test)]
mod tests;
