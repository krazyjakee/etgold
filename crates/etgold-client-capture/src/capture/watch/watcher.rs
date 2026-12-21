//! Disk file watcher (`SceneFileWatcher`) and `ScenePlan` reload diffing (`diff_scene_plans`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use etgold_cgame::scene_plan::MAX_SCENE_FILE_BYTES;
use etgold_cgame::{SceneEntity, ScenePlan};
use etgold_cvar::{CmdArgs, CvarRegistry};

use super::super::scene::{CvarReloadPolicy, classify_cvar_change};
use crate::cmd::default_extension;

/// Disk poll interval for `--watch` scene and auxiliary file changes.
pub(super) const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Window after a file's mtime during which we still re-read and hash its content even if
/// `(mtime, len)` matches, catching rapid same-length edits on coarse-timestamp filesystems.
const COARSE_MTIME_WINDOW: Duration = Duration::from_secs(2);
/// Maximum auxiliary `.cfg` / `.etgfx` files tracked alongside the scene file.
const MAX_WATCHED_AUX_FILES: usize = 64;

/// Summary of differences between an active [`ScenePlan`] and a reloaded [`ScenePlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::capture) struct ScenePlanDiff {
    pub map_changed: bool,
    pub needs_map_reload: bool,
    pub needs_vid_restart: bool,
    pub preset_changed: bool,
    pub top_level_cvars_changed: bool,
    pub time_changed: bool,
    pub weather_changed: bool,
    pub entities_changed: bool,
    pub state_changed: bool,
    pub shots_changed: bool,
}

/// Computes the reload requirements for transitioning from `old` to `new` during `--watch`.
///
/// Changing only cameras, live cvars, `[time]`, `[[entity]]`, or `[weather]` keeps
/// `needs_map_reload == false` and `needs_vid_restart == false` so the BSP is never reloaded.
/// Changing an unreloadable mid-session cvar (`r_mode`, `fs_*`, `ROM`, `INIT`, etc.) returns an
/// `Err` so `--watch` can report the error in `last.json` and keep the last good scene alive.
pub(in crate::capture) fn diff_scene_plans(
    old: &ScenePlan,
    new: &ScenePlan,
    reg: &CvarRegistry,
    loaded_map: Option<&str>,
    cli_preset_explicit: bool,
) -> Result<ScenePlanDiff, String> {
    let mut diff = ScenePlanDiff::default();

    let order_changed = old.map_order.len() != new.map_order.len()
        || old
            .map_order
            .iter()
            .zip(&new.map_order)
            .any(|(a, b)| !a.eq_ignore_ascii_case(b));
    let first_differs_from_loaded = loaded_map.is_some_and(|cur| {
        new.render_queue
            .first()
            .is_some_and(|item| !item.map.eq_ignore_ascii_case(cur))
    });
    if order_changed || first_differs_from_loaded {
        diff.map_changed = true;
        diff.needs_map_reload = true;
    }

    if !cli_preset_explicit && old.preset != new.preset {
        diff.preset_changed = true;
        diff.needs_map_reload = true;
    }

    let mut old_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
    for (k, v) in &old.cvars {
        old_lower.insert(k.to_ascii_lowercase(), (k.as_str(), v.as_str()));
    }
    let mut new_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
    for (k, v) in &new.cvars {
        new_lower.insert(k.to_ascii_lowercase(), (k.as_str(), v.as_str()));
    }

    for (k, &(orig_name, _)) in &old_lower {
        if !new_lower.contains_key(k) {
            diff.top_level_cvars_changed = true;
            match classify_cvar_change(reg, orig_name) {
                CvarReloadPolicy::Live => {}
                CvarReloadPolicy::MapReload => diff.needs_map_reload = true,
                CvarReloadPolicy::VidRestartRenderReload => {
                    diff.needs_vid_restart = true;
                    diff.needs_map_reload = true;
                }
                CvarReloadPolicy::Unsupported(reason) => {
                    return Err(format!(
                        "cannot remove top-level cvar '{orig_name}' during --watch: {reason}"
                    ));
                }
            }
            if k == "r_visualpreset" {
                diff.preset_changed = true;
            }
        }
    }

    for (k, &(orig_name, new_val)) in &new_lower {
        let old_val = old_lower.get(k).map(|(_, v)| *v);
        if old_val != Some(new_val) {
            diff.top_level_cvars_changed = true;
            match classify_cvar_change(reg, orig_name) {
                CvarReloadPolicy::Live => {}
                CvarReloadPolicy::MapReload => diff.needs_map_reload = true,
                CvarReloadPolicy::VidRestartRenderReload => {
                    diff.needs_vid_restart = true;
                    diff.needs_map_reload = true;
                }
                CvarReloadPolicy::Unsupported(reason) => {
                    return Err(format!(
                        "cannot change top-level cvar '{orig_name}' during --watch: {reason}"
                    ));
                }
            }
            if k == "r_visualpreset" {
                diff.preset_changed = true;
            }
        }
    }

    // Validate per-shot/variant cvar overrides up front so an unsupported cvar fails cleanly
    // before mutating active state.
    for item in &new.render_queue {
        for (name, val) in &item.overrides {
            if reg.get_str(name) != Some(val.as_str())
                && let CvarReloadPolicy::Unsupported(reason) = classify_cvar_change(reg, name)
            {
                return Err(format!(
                    "shot '{}' (variant {:?}) cannot override cvar '{name}': {reason}",
                    item.shot_name, item.variant_name
                ));
            }
        }
    }

    diff.time_changed = old.time != new.time;
    diff.weather_changed = old.weather != new.weather;
    diff.entities_changed = old.entities != new.entities;
    diff.state_changed = old.state != new.state;
    diff.shots_changed = old.shots != new.shots;
    Ok(diff)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileMeta {
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchedFileKind {
    Scene,
    Cfg,
    Etgfx,
}

#[derive(Debug, Clone)]
struct WatchedEntry {
    path: PathBuf,
    kind: WatchedFileKind,
    last_meta: Option<FileMeta>,
    last_hash: Option<u64>,
    last_missing: bool,
}

/// Changes detected by [`SceneFileWatcher::poll`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::capture) struct WatchPollResult {
    pub scene_changed: bool,
    pub changed_cfgs: Vec<PathBuf>,
    pub etgfx_changed: bool,
}

impl WatchPollResult {
    #[must_use]
    pub(super) fn any(&self) -> bool {
        self.scene_changed || !self.changed_cfgs.is_empty() || self.etgfx_changed
    }
}

/// Polling watcher for the active `--scene` file and any referenced `.cfg` / `.etgfx` files.
pub(in crate::capture) struct SceneFileWatcher {
    entries: Vec<WatchedEntry>,
    last_poll: Instant,
}

impl SceneFileWatcher {
    /// Creates a watcher initialized with the current disk fingerprints of `scene_path` and any
    /// auxiliary `.cfg` / `.etgfx` files referenced by `plan` or startup `+exec` lines.
    pub(in crate::capture) fn new(
        scene_path: PathBuf,
        plan: &ScenePlan,
        console_lines: &[String],
        home_game: Option<&Path>,
    ) -> Self {
        let mut watcher = Self {
            entries: Vec::new(),
            last_poll: Instant::now(),
        };
        watcher.rebuild_entries(scene_path, plan, console_lines, home_game);
        watcher
    }

    /// Refreshes the watched path list and snapshots current disk hashes so a manual `reload` or
    /// `scene` switch does not immediately trigger a redundant poll reload.
    pub(in crate::capture) fn sync_after_reload(
        &mut self,
        scene_path: PathBuf,
        plan: &ScenePlan,
        console_lines: &[String],
        home_game: Option<&Path>,
    ) {
        self.rebuild_entries(scene_path, plan, console_lines, home_game);
        self.last_poll = Instant::now();
    }

    fn rebuild_entries(
        &mut self,
        scene_path: PathBuf,
        plan: &ScenePlan,
        console_lines: &[String],
        home_game: Option<&Path>,
    ) {
        let mut entries = Vec::new();
        entries.push(snapshot_entry(scene_path.clone(), WatchedFileKind::Scene));

        let mut seen = BTreeSet::new();
        seen.insert(scene_path.clone());
        let aux = collect_referenced_aux_files(&scene_path, plan, console_lines, home_game);
        for (path, kind) in aux {
            if entries.len() > MAX_WATCHED_AUX_FILES {
                break;
            }
            if seen.insert(path.clone()) {
                entries.push(snapshot_entry(path, kind));
            }
        }
        self.entries = entries;
    }

    /// Polls watched files if at least [`WATCH_POLL_INTERVAL`] (~200 ms) has elapsed.
    pub(in crate::capture) fn poll(&mut self) -> Option<WatchPollResult> {
        if self.last_poll.elapsed() < WATCH_POLL_INTERVAL {
            return None;
        }
        self.last_poll = Instant::now();
        self.poll_now()
    }

    /// Polls watched files immediately regardless of interval (used by `poll` and unit tests).
    pub(super) fn poll_now(&mut self) -> Option<WatchPollResult> {
        let now = SystemTime::now();
        let mut result = WatchPollResult::default();
        for entry in &mut self.entries {
            if check_entry_changed(entry, now) {
                match entry.kind {
                    WatchedFileKind::Scene => result.scene_changed = true,
                    WatchedFileKind::Cfg => result.changed_cfgs.push(entry.path.clone()),
                    WatchedFileKind::Etgfx => result.etgfx_changed = true,
                }
            }
        }
        result.any().then_some(result)
    }
}

fn snapshot_entry(path: PathBuf, kind: WatchedFileKind) -> WatchedEntry {
    let mut entry = WatchedEntry {
        path,
        kind,
        last_meta: None,
        last_hash: None,
        last_missing: false,
    };
    match std::fs::metadata(&entry.path) {
        Ok(meta) => {
            entry.last_meta = Some(FileMeta {
                modified: meta.modified().ok(),
                len: meta.len(),
            });
            if meta.len() <= MAX_SCENE_FILE_BYTES as u64
                && let Ok(bytes) = std::fs::read(&entry.path)
            {
                entry.last_hash = Some(crate::render::clock::fnv1a_64(&bytes));
            }
        }
        Err(_) => {
            entry.last_missing = true;
        }
    }
    entry
}

fn check_entry_changed(entry: &mut WatchedEntry, now: SystemTime) -> bool {
    let meta = match std::fs::metadata(&entry.path) {
        Ok(m) => m,
        Err(_) => {
            if !entry.last_missing {
                entry.last_missing = true;
                entry.last_meta = None;
                entry.last_hash = None;
                return true;
            }
            return false;
        }
    };
    let cur_meta = FileMeta {
        modified: meta.modified().ok(),
        len: meta.len(),
    };
    if cur_meta.len > MAX_SCENE_FILE_BYTES as u64 {
        let changed = entry.last_missing || entry.last_meta != Some(cur_meta);
        entry.last_missing = false;
        entry.last_meta = Some(cur_meta);
        entry.last_hash = None;
        return changed;
    }
    let within_coarse = cur_meta
        .modified
        .and_then(|m| now.duration_since(m).ok())
        .is_some_and(|age| age <= COARSE_MTIME_WINDOW);
    if !entry.last_missing && entry.last_meta == Some(cur_meta) && !within_coarse {
        return false;
    }
    let Ok(bytes) = std::fs::read(&entry.path) else {
        return false;
    };
    let h = crate::render::clock::fnv1a_64(&bytes);
    let changed = entry.last_missing || entry.last_hash != Some(h);
    entry.last_missing = false;
    entry.last_meta = Some(cur_meta);
    entry.last_hash = Some(h);
    changed
}

fn resolve_existing_file(
    raw: &str,
    scene_dir: Option<&Path>,
    home_game: Option<&Path>,
) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let p = Path::new(trimmed);
    if p.is_file() {
        return Some(p.to_path_buf());
    }
    if let Some(dir) = scene_dir {
        let candidate = dir.join(p);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(dir) = home_game {
        let candidate = dir.join(p);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn collect_referenced_aux_files(
    scene_path: &Path,
    plan: &ScenePlan,
    console_lines: &[String],
    home_game: Option<&Path>,
) -> Vec<(PathBuf, WatchedFileKind)> {
    let mut out = Vec::new();
    let scene_dir = scene_path.parent().filter(|p| !p.as_os_str().is_empty());

    // 1. `+exec` / `+execq` config files passed on the launch command line.
    for line in console_lines {
        let args = CmdArgs::tokenize(line);
        if args.argc() >= 2
            && (args.argv(0).eq_ignore_ascii_case("exec")
                || args.argv(0).eq_ignore_ascii_case("execq"))
        {
            let name = default_extension(args.argv(1), ".cfg");
            if let Some(found) = resolve_existing_file(&name, scene_dir, home_game) {
                out.push((found, WatchedFileKind::Cfg));
            }
        }
    }

    // 2. Cvar values referencing `.cfg` or `.etgfx` files (top-level + per-shot/variant).
    let mut inspect_cvar_val = |val: &str| {
        let lower = val.trim().to_ascii_lowercase();
        let kind = if lower.ends_with(".cfg") {
            Some(WatchedFileKind::Cfg)
        } else if lower.ends_with(".etgfx") {
            Some(WatchedFileKind::Etgfx)
        } else {
            None
        };
        if let Some(kind) = kind
            && let Some(found) = resolve_existing_file(val, scene_dir, home_game)
        {
            out.push((found, kind));
        }
    };
    for val in plan.cvars.values() {
        inspect_cvar_val(val);
    }
    for shot in &plan.shots {
        for val in shot.cvars.values() {
            inspect_cvar_val(val);
        }
        for vmap in shot.variants.values() {
            for val in vmap.values() {
                inspect_cvar_val(val);
            }
        }
    }

    // 3. `.etgfx` files referenced by synthetic `[[entity]]` effects or present in
    //    `fs_homepath/<fs_game>/scripts/`.
    let mut has_effect_entity = false;
    for entity in plan
        .entities
        .iter()
        .chain(plan.shots.iter().flat_map(|s| s.entities.iter()))
    {
        if let SceneEntity::Effect(eff) = entity {
            has_effect_entity = true;
            if eff.etgfx.to_ascii_lowercase().ends_with(".etgfx")
                && let Some(found) = resolve_existing_file(&eff.etgfx, scene_dir, home_game)
            {
                out.push((found, WatchedFileKind::Etgfx));
            }
        }
    }
    if has_effect_entity
        && let Some(home) = home_game
        && let Ok(rd) = std::fs::read_dir(home.join("scripts"))
    {
        let mut etgfx_files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("etgfx"))
            })
            .collect();
        etgfx_files.sort();
        for path in etgfx_files {
            out.push((path, WatchedFileKind::Etgfx));
        }
    }

    out
}
