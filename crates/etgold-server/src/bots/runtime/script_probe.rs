//! Map script/hint file probing, stock `.bot.toml` loading, and atomic navcache writes.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use etgold_bsp::EgwNavMesh;
use etgold_vfs::Vfs;

use super::{BotScriptSummary, map_ai};
use crate::bots::classic_modes::{
    ClassicBotHints, GoalsGmApplyReport, ParsedGoalsGm, parse_goals_gm,
};

static REBAKE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn read_map_text_candidate(
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    rel_path: &str,
) -> Option<(String, String)> {
    let (path, bytes) = map_ai::read_candidate(vfs, home_game_dir, rel_path, 4 * 1024 * 1024)?;
    Some((path, etgold_vfs::decode_et_text_owned(bytes)))
}

pub(super) fn stock_hints(map: &str) -> Option<(String, ClassicBotHints)> {
    let data = match map.to_ascii_lowercase().as_str() {
        "battery" => include_str!("stock/battery.bot.toml"),
        "fueldump" => include_str!("stock/fueldump.bot.toml"),
        "goldrush" => include_str!("stock/goldrush.bot.toml"),
        "oasis" => include_str!("stock/oasis.bot.toml"),
        "radar" => include_str!("stock/radar.bot.toml"),
        "railgun" => include_str!("stock/railgun.bot.toml"),
        _ => return None,
    };
    Some((
        format!("builtin:{map}.bot.toml"),
        ClassicBotHints::parse_toml(data).ok()?,
    ))
}

pub(super) fn load_bot_hints_with_home(
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    map_name: &str,
) -> Option<(String, ClassicBotHints)> {
    let trimmed = map_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rel = format!("maps/{trimmed}.bot.toml");
    let (source, text) = read_map_text_candidate(vfs, home_game_dir, &rel)?;
    match ClassicBotHints::parse_toml(&text) {
        Ok(hints) => Some((source, hints)),
        Err(err) => {
            tracing::warn!(path = %source, %err, "ignoring invalid .bot.toml hints");
            None
        }
    }
}

pub(super) fn load_goals_gm_with_home(
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    map_name: &str,
) -> Option<(String, ParsedGoalsGm)> {
    let trimmed = map_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidates = [
        format!("maps/{trimmed}_goals.gm"),
        format!("nav/{trimmed}_goals.gm"),
        format!("omni-bot/et/nav/{trimmed}_goals.gm"),
        format!("{trimmed}_goals.gm"),
    ];
    for rel in candidates {
        let Some((source, text)) = read_map_text_candidate(vfs, home_game_dir, &rel) else {
            continue;
        };
        match parse_goals_gm(&text) {
            Ok(parsed) => return Some((source, parsed)),
            Err(err) => {
                tracing::warn!(path = %source, %err, "ignoring invalid _goals.gm file");
            }
        }
    }
    None
}

pub(super) fn probe_first_existing_map_file(
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    rel_candidates: &[String],
) -> Option<String> {
    for rel in rel_candidates {
        if let Some(home_dir) = home_game_dir {
            let disk = home_dir.join(rel);
            if disk.is_file() {
                return Some(disk.to_string_lossy().into_owned());
            }
        }
        if vfs.exists(rel) || vfs.exists_discoverable(rel) {
            return Some(format!("vfs:{rel}"));
        }
    }
    None
}

pub(super) fn probe_map_scripts(
    map_name: &str,
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    loaded_hints: Option<&(String, ClassicBotHints)>,
    loaded_gm: Option<&(String, ParsedGoalsGm)>,
    gm_report: Option<GoalsGmApplyReport>,
    navlinks: Option<(String, usize)>,
) -> BotScriptSummary {
    let trimmed = map_name.trim();
    let mut summary = BotScriptSummary {
        map_name: trimmed.to_owned(),
        ..BotScriptSummary::default()
    };
    if let Some((path, hints)) = loaded_hints {
        summary.bot_toml_path = Some(path.clone());
        summary.bot_toml_spots = hints.spots.len();
        summary.bot_toml_stages = hints.stages.len();
        summary.bot_toml_triggers = hints.triggers.len();
    }
    if let Some((path, parsed)) = loaded_gm {
        summary.goals_gm_path = Some(path.clone());
        if let Some(rep) = gm_report {
            summary.goals_gm_imported = rep.imported_goals;
            summary.goals_gm_updated = rep.updated_goals;
            summary.goals_gm_routes = rep.imported_route_nodes;
            summary.goals_gm_branches = rep.imported_route_branches;
        }
        summary.loaded_route_nodes = parsed.routes.iter().map(|r| r.name.clone()).collect();
        summary.loaded_goal_routes = parsed
            .map_routes
            .iter()
            .map(|(goal, branches)| {
                let b: Vec<(String, f32)> = branches
                    .iter()
                    .map(|br| (br.node_name.clone(), br.weight))
                    .collect();
                (goal.clone(), b)
            })
            .collect();
    }
    if !trimmed.is_empty() {
        summary.map_script_path =
            probe_first_existing_map_file(vfs, home_game_dir, &[format!("maps/{trimmed}.script")]);
        summary.map_gm_path = probe_first_existing_map_file(
            vfs,
            home_game_dir,
            &[
                format!("maps/{trimmed}.gm"),
                format!("nav/{trimmed}.gm"),
                format!("omni-bot/et/nav/{trimmed}.gm"),
            ],
        );
        if let Some((path, count)) = navlinks {
            summary.navlinks_override_path = Some(path);
            summary.navlinks_override_count = count;
        } else {
            summary.navlinks_override_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[format!("maps/{trimmed}.navlinks.toml")],
            );
        }
    }
    summary
}

pub(super) fn write_encoded_navmesh_atomic(
    cache_path: &Path,
    nav: &EgwNavMesh,
) -> Result<(), String> {
    let encoded = nav.encode().map_err(|e| e.to_string())?;
    let Some(cache_dir) = cache_path.parent() else {
        return Err("navcache path has no parent directory".to_owned());
    };
    fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let seq = REBAKE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = cache_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("nav.egwnav");
    let tmp_path = cache_dir.join(format!(
        ".{file_name}.{}.{seq}.rebake.tmp",
        std::process::id()
    ));
    fs::write(&tmp_path, &encoded).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        e.to_string()
    })?;
    fs::rename(&tmp_path, cache_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        e.to_string()
    })
}
