//! Offline / Map Explore initial-state evaluator for W:ET map scripts (`maps/<map>.script`).
//!
//! In Wolfenstein: Enemy Territory, many map entities (`script_mover`, `misc_gamemodel`,
//! `func_constructible`, `func_static`, `func_explosive`, `misc_mg42`, etc.) are placed at
//! authoring/staging origins in the BSP and then positioned, rotated, attached to vehicle tags,
//! snapped onto spline paths, or hidden/removed by their `spawn` blocks in `maps/<map>.script`
//! (e.g. Goldrush's truck `faceangles 0 90 0`, wheel and gold crate `attachtotag`, tank
//! `followspline` + `tank_shell`/`tank_turret` tag chains, and hidden constructed/damaged stages).
//!
//! This module evaluates BSP spawnflag initial visibility and simulates the map script's `spawn`
//! phase in bounded virtual time (strictly in id Tech 3 Z-up space) so offline Map Explore and
//! `/map` / `/devmap` sessions render and collide with scripted objects in their true match-start
//! poses, without ever affecting live server or demo snapshots.

use std::collections::HashMap;

use etgold_bsp::{BspEntity, BspMap};
use etgold_cgame::SplinePaths;
use etgold_vfs::Vfs;
use glam::Vec3;
use tracing::debug;

mod parse;
mod resolve;
mod sim;
#[cfg(test)]
mod tests;

use parse::ParsedMapScript;
pub(crate) use parse::{for_each_script_segment, split_tokens};

/// Maximum virtual time simulated for initial `spawn` settling (10 seconds covers stock map
/// opening moves such as Fueldump's tank-bay garage doors and Battery's bunker gates).
const MAX_SIM_TIME_MS: i32 = 10_000;

/// Hard upper bound on total executed script statements across all actors so malformed or
/// looping untrusted community scripts can never stall map loading.
const MAX_TOTAL_STEPS: usize = 16_384;

/// Hard upper bound on executed statements per actor.
const MAX_ACTOR_STEPS: usize = 1_024;

/// Maximum recursive `trigger` call depth.
const MAX_TRIGGER_DEPTH: usize = 16;

/// Maximum `attachtotag` / `attatchtotrain` chain depth.
const MAX_ATTACH_DEPTH: usize = 16;

/// Number of `accum` / `globalaccum` registers (`MAX_SCRIPT_ACCUM_BUFFERS` in W:ET).
const NUM_ACCUMS: usize = 10;

/// Maximum script size accepted from untrusted maps (4 MiB).
const MAX_SCRIPT_BYTES: usize = 4 * 1024 * 1024;

/// Stock mounted MG42 model used when `misc_mg42` omits an explicit `model` key.
const DEFAULT_MG42_MODEL: &str = "models/mapobjects/weapons_sd/mg42_b.md3";

/// `SP_script_mover` spawnflag bit 0 (`TRIGGERSPAWN`): starts hidden until triggered.
const SCRIPT_MOVER_TRIGGER_SPAWN: u32 = 1;

/// `SP_func_constructible` spawnflag bit 0 (`START_BUILT`): starts visible only when set.
const FUNC_CONSTRUCTIBLE_START_BUILT: u32 = 1;

/// `SP_func_static` / `SP_func_explosive` spawnflag bit 0 (`START_INVIS`): starts hidden.
const FUNC_START_INVIS: u32 = 1;

/// `SP_func_rotating` spawnflag bit 0 (`START_ON`): spins from spawn (otherwise stationary).
const FUNC_ROTATING_START_ON: u32 = 1;
/// `SP_func_rotating` spawnflag bit 2 (`X_AXIS`): spin about roll (`apos.trDelta[2]`).
const FUNC_ROTATING_X_AXIS: u32 = 4;
/// `SP_func_rotating` spawnflag bit 3 (`Y_AXIS`): spin about pitch (`apos.trDelta[0]`).
const FUNC_ROTATING_Y_AXIS: u32 = 8;
/// `SP_func_rotating` default `speed` (degrees per second).
const FUNC_ROTATING_DEFAULT_SPEED: f32 = 100.0;
/// Largest accepted spin rate (degrees per second) from untrusted maps / scripts.
const MAX_ANGULAR_SPEED: f32 = 36_000.0;

/// Resolved initial match-start state for a single BSP entity in id Tech 3 Z-up space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedEntityState {
    /// World-space origin (ET Z-up).
    pub origin: Vec3,
    /// World-space Euler angles `[pitch, yaw, roll]` in degrees (ET Z-up).
    pub angles: Vec3,
    /// Whether the entity is initially visible (not hidden by spawnflags, `setstate invisible`,
    /// `setstate underconstruction`, or `remove`).
    pub visible: bool,
    /// Whether the entity's angles were explicitly initialized (either by an angled BSP class
    /// or by a script command such as `faceangles` / `followspline` / `attachtotag`).
    pub has_angles: bool,
    /// Constant spin `[pitch, yaw, roll]` in degrees per second (`apos.trType == TR_LINEAR`)
    /// left running at match start by `setrotation` or a `START_ON` `func_rotating` (Battery's
    /// lighthouse beam and radar dish). Zero for still entities and tag-attached children.
    pub angular_velocity: Vec3,
}

/// Resolved initial states for every entity in a [`BspMap`] (1:1 indexed with `bsp.entities`).
#[derive(Debug, Clone, Default)]
pub struct MapScriptInitialState {
    entities: Vec<ResolvedEntityState>,
}

impl MapScriptInitialState {
    /// Look up the resolved initial state for BSP entity `index`.
    #[must_use]
    pub fn entity(&self, index: usize) -> Option<&ResolvedEntityState> {
        self.entities.get(index)
    }
}

/// Normalized map stem (e.g. `"maps/goldrush.bsp"` -> `"goldrush"`).
fn normalize_map_stem(map_name: &str) -> &str {
    let trimmed = map_name.trim().trim_matches(['/', '\\']);
    let without_dir = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    without_dir
        .strip_suffix(".bsp")
        .or_else(|| without_dir.strip_suffix(".BSP"))
        .unwrap_or(without_dir)
}

/// Evaluates initial BSP spawnflag states and `maps/<map>.script` `spawn` blocks for offline
/// Map Explore / `/map` / `/devmap` sessions.
#[must_use]
pub fn evaluate_map_initial_state(
    bsp: &BspMap,
    map_name: &str,
    vfs: Option<&Vfs>,
) -> MapScriptInitialState {
    let script_text = vfs.and_then(|v| {
        let stem = normalize_map_stem(map_name);
        if stem.is_empty() {
            return None;
        }
        let path = format!("maps/{stem}.script");
        match v.read_string(&path) {
            Ok(txt) if txt.len() <= MAX_SCRIPT_BYTES => Some(txt),
            Ok(txt) => {
                debug!(
                    path,
                    bytes = txt.len(),
                    "ignoring oversized map script in offline initial-state evaluator"
                );
                None
            }
            Err(_) => None,
        }
    });
    evaluate_entities_initial_state(&bsp.entities, script_text.as_deref(), vfs)
}

/// Evaluates initial states for `entities` given an optional map script and an optional VFS (for
/// reading parent `.md3`/`.mdc`/`.tag` attachment poses).
#[must_use]
pub(crate) fn evaluate_entities_initial_state(
    entities: &[BspEntity],
    script_text: Option<&str>,
    vfs: Option<&Vfs>,
) -> MapScriptInitialState {
    let mut sim = MapScriptSim::new(entities);
    if let Some(text) = script_text {
        let script = ParsedMapScript::parse(text);
        sim.run_spawn_phase(&script);
    }
    sim.resolve_final_states(vfs)
}

/// Last spline movement state of an entity (used both for its own pose and for `attatchtotrain`
/// cars following a `followpath` head).
#[derive(Debug, Clone, Copy)]
struct SplineEndState {
    spline_path_signed: i32,
    is_linear_path: bool,
    length: f32,
}

/// Per-entity mutable simulation state.
#[derive(Debug, Clone)]
struct SimEntity {
    scriptname: Option<String>,
    tag_model: Option<String>,
    tagent: Option<String>,
    origin: Vec3,
    angles: Vec3,
    has_angles: bool,
    visible: bool,
    removed: bool,
    accums: [i32; NUM_ACCUMS],
    /// `(parent_entity_idx, tag_name)` set by `attachtotag`.
    tag_parent: Option<(usize, String)>,
    /// `(parent_entity_idx, car_length)` set by `attatchtotrain`.
    train_parent: Option<(usize, f32)>,
    /// Last `followspline` / `followpath` state (kept for `attatchtotrain` children).
    spline_end: Option<SplineEndState>,
    /// Constant `apos.trDelta` spin in degrees per second (`setrotation` / `func_rotating`).
    angular_velocity: Vec3,
    /// Virtual time (ms) the current spin started (`apos.trTime`).
    rotation_start_ms: i32,
}

/// Execution cursor for one script actor (`Option<usize>` entity index, `None` = `game_manager`).
#[derive(Debug, Clone)]
struct ScriptActor {
    /// Entity index in `SimEntity` list, or `None` for the virtual `game_manager` actor.
    entity_idx: Option<usize>,
    /// Lowercased `scriptname` of this actor.
    scriptname: String,
    /// Current event key (`"spawn"` or `"trigger:<name>"`).
    event: String,
    /// Next statement index inside `event`.
    pc: usize,
    /// Virtual time (ms) when this actor next wakes up.
    wake_time_ms: i32,
    /// Whether this actor is still running.
    active: bool,
    /// Steps executed by this actor so far.
    steps: usize,
}

/// Result of running an inline nested `trigger` call on the same actor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecOutcome {
    /// Block reached its end normally or aborted via `abort_if_*`.
    CompletedOrAborted,
    /// Block suspended on a `wait` or blocking movement; `actor` now holds the suspended state.
    Suspended,
    /// Block called `resetscript`, replacing the caller's continuation permanently.
    ResetScript,
}

/// Result of executing an `accum` / `globalaccum` statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccumOutcome {
    Continue,
    Abort,
    Suspended,
    ResetScript,
}

struct MapScriptSim {
    entities: Vec<SimEntity>,
    /// Lowercase `targetname` -> all matching entity indices (BSP order).
    by_targetname: HashMap<String, Vec<usize>>,
    /// Parsed BSP spline paths (`info_train_spline_main` / `info_train_spline_control`).
    splines: SplinePaths,
    /// Lowercase spline `targetname` -> 0-based index in `splines`.
    spline_by_name: HashMap<String, usize>,
    /// Global accumulators (`globalaccum 0..9`).
    global_accums: [i32; NUM_ACCUMS],
    /// Virtual `game_manager` accumulators (`accum 0..9`).
    gm_accums: [i32; NUM_ACCUMS],
    /// All active/completed actors.
    actors: Vec<ScriptActor>,
    /// Lowercase `scriptname` -> actor indices in `actors`.
    actors_by_scriptname: HashMap<String, Vec<usize>>,
    /// Total executed script statements.
    total_steps: usize,
}

/// Returns a non-inline external model path (`Some`) or `None` for empty/`*N` models.
fn non_inline_model(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|m| !m.is_empty() && !m.starts_with('*'))
        .map(str::to_owned)
}

/// Initial BSP visibility derived purely from entity class + `spawnflags` before scripts run.
fn initial_bsp_visibility(ent: &BspEntity) -> bool {
    let Some(class) = ent.classname() else {
        return true;
    };
    let spawnflags = ent
        .get("spawnflags")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if class.eq_ignore_ascii_case("func_brushmodel") {
        // `SP_func_brushmodel`: template brush model only swapped into constructibles/explosives.
        false
    } else if class.eq_ignore_ascii_case("func_constructible") {
        spawnflags & FUNC_CONSTRUCTIBLE_START_BUILT != 0
    } else if class.eq_ignore_ascii_case("script_mover") {
        spawnflags & SCRIPT_MOVER_TRIGGER_SPAWN == 0
    } else if class.eq_ignore_ascii_case("func_static")
        || class.eq_ignore_ascii_case("func_explosive")
    {
        spawnflags & FUNC_START_INVIS == 0
    } else {
        true
    }
}

/// Whether `ent` seeds its initial orientation from the BSP `angles` / `angle` key.
fn class_uses_spawn_angles(ent: &BspEntity) -> bool {
    const ANGLED_CLASSES: [&str; 6] = [
        "script_mover",
        "func_pendulum",
        "func_train_rotating",
        "misc_gamemodel",
        "props_decoration",
        "misc_mg42",
    ];
    ent.classname()
        .is_some_and(|c| ANGLED_CLASSES.iter().any(|a| a.eq_ignore_ascii_case(c)))
}

/// `SP_func_rotating`: the spawn spin (`apos.trDelta`, degrees per second) of a `START_ON`
/// `func_rotating` about yaw (default), roll (`X_AXIS`) or pitch (`Y_AXIS`); zero otherwise.
fn func_rotating_velocity(ent: &BspEntity) -> Vec3 {
    if !ent
        .classname()
        .is_some_and(|c| c.eq_ignore_ascii_case("func_rotating"))
    {
        return Vec3::ZERO;
    }
    let flags = ent
        .get("spawnflags")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if flags & FUNC_ROTATING_START_ON == 0 {
        return Vec3::ZERO;
    }
    let speed = ent
        .get("speed")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v != 0.0)
        .unwrap_or(FUNC_ROTATING_DEFAULT_SPEED)
        .clamp(-MAX_ANGULAR_SPEED, MAX_ANGULAR_SPEED);
    if flags & FUNC_ROTATING_X_AXIS != 0 {
        Vec3::new(0.0, 0.0, speed)
    } else if flags & FUNC_ROTATING_Y_AXIS != 0 {
        Vec3::new(speed, 0.0, 0.0)
    } else {
        Vec3::new(0.0, speed, 0.0)
    }
}

/// `atoi`-style parse of one `setrotation` component (degrees per second).
fn parse_rotation_component(token: Option<&String>) -> f32 {
    token
        .and_then(|t| {
            t.parse::<i32>()
                .ok()
                .map(|v| v as f32)
                .or_else(|| t.parse::<f32>().ok().map(f32::trunc))
        })
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .clamp(-MAX_ANGULAR_SPEED, MAX_ANGULAR_SPEED)
}

/// Model path that provides tags for `ent` when another entity calls `attachtotag` on it.
fn entity_tag_model(ent: &BspEntity) -> Option<String> {
    let class = ent.classname()?;
    if class.eq_ignore_ascii_case("script_mover") || class.eq_ignore_ascii_case("props_decoration")
    {
        non_inline_model(ent.get("model2"))
    } else if class.eq_ignore_ascii_case("misc_gamemodel") {
        non_inline_model(ent.get("model"))
    } else if class.eq_ignore_ascii_case("misc_mg42") {
        Some(non_inline_model(ent.get("model")).unwrap_or_else(|| DEFAULT_MG42_MODEL.to_owned()))
    } else {
        None
    }
}
