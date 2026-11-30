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

use std::collections::{HashMap, HashSet};

use etgold_bsp::{BspEntity, BspMap};
use etgold_cgame::interp::EF_PATH_LINK;
use etgold_cgame::{SplinePaths, attach_to_tag};
use etgold_models::{Md3Model, TagFile, angles_to_axis};
use etgold_net::{EntityState, Trajectory, TrajectoryType};
use etgold_physics::bg_move::vectoangles;
use etgold_vfs::Vfs;
use glam::{Mat3, Vec3};
use tracing::debug;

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

    /// Number of tracked BSP entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entities.len()
    }

    /// Whether no entities are tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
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
    evaluate_map_initial_state_with_script(bsp, script_text.as_deref(), vfs)
}

/// Evaluates initial entity states given an explicit map script string and optional VFS (for
/// reading parent `.md3`/`.mdc`/`.tag` attachment poses).
#[must_use]
pub fn evaluate_map_initial_state_with_script(
    bsp: &BspMap,
    script_text: Option<&str>,
    vfs: Option<&Vfs>,
) -> MapScriptInitialState {
    evaluate_entities_initial_state(&bsp.entities, script_text, vfs)
}

/// Evaluates initial states for a slice of [`BspEntity`] definitions given an optional map script
/// and optional VFS.
#[must_use]
pub fn evaluate_entities_initial_state(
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

/// One parsed statement inside a script event block (tokens already split, quotes stripped).
#[derive(Debug, Clone)]
struct ScriptStmt {
    tokens: Vec<String>,
}

/// All parsed event blocks for one `<scriptname>` section.
#[derive(Debug, Clone, Default)]
struct ScriptEntityBlock {
    /// Event key (`"spawn"` or `"trigger:<action>"`, lowercased) -> statements.
    events: HashMap<String, Vec<ScriptStmt>>,
}

/// Parsed `maps/<map>.script` keyed by lowercase `scriptname`.
#[derive(Debug, Clone, Default)]
struct ParsedMapScript {
    blocks: HashMap<String, ScriptEntityBlock>,
}

impl ParsedMapScript {
    fn parse(input: &str) -> Self {
        let cleaned = strip_comments(input);
        let mut blocks: HashMap<String, ScriptEntityBlock> = HashMap::new();
        let mut depth: usize = 0;
        let mut current_entity: Option<String> = None;
        let mut current_event: Option<String> = None;

        for raw_line in cleaned.lines() {
            let mut seg_start = 0usize;
            let bytes = raw_line.as_bytes();
            let mut in_quotes = false;
            let mut i = 0usize;
            while i <= bytes.len() {
                let b = bytes.get(i).copied();
                if b == Some(b'"') {
                    in_quotes = !in_quotes;
                    i += 1;
                    continue;
                }
                let is_brace = !in_quotes && matches!(b, Some(b'{') | Some(b'}'));
                if is_brace || i == bytes.len() {
                    let seg = raw_line[seg_start..i].trim();
                    if !seg.is_empty() {
                        let toks = split_tokens(seg);
                        if !toks.is_empty() {
                            match depth {
                                0 => {
                                    current_entity = Some(toks[0].to_ascii_lowercase());
                                    current_event = None;
                                }
                                1 => {
                                    let head = toks[0].to_ascii_lowercase();
                                    current_event = if head == "spawn" {
                                        Some("spawn".to_owned())
                                    } else if head == "trigger" && toks.len() >= 2 {
                                        Some(format!("trigger:{}", toks[1].to_ascii_lowercase()))
                                    } else {
                                        // Other events (`death`, `built`, `destroyed`, `activate`,
                                        // etc.) are never invoked during `spawn`.
                                        None
                                    };
                                }
                                _ => {
                                    if let (Some(ent), Some(ev)) =
                                        (current_entity.as_ref(), current_event.as_ref())
                                    {
                                        blocks
                                            .entry(ent.clone())
                                            .or_default()
                                            .events
                                            .entry(ev.clone())
                                            .or_default()
                                            .push(ScriptStmt { tokens: toks });
                                    }
                                }
                            }
                        }
                    }
                    if b == Some(b'{') {
                        depth = depth.saturating_add(1);
                    } else if b == Some(b'}') {
                        depth = depth.saturating_sub(1);
                        if depth <= 1 {
                            current_event = None;
                        }
                        if depth == 0 {
                            current_entity = None;
                        }
                    }
                    seg_start = i + 1;
                }
                i += 1;
            }
        }

        Self { blocks }
    }

    fn get_event(&self, scriptname: &str, event: &str) -> Option<&[ScriptStmt]> {
        self.blocks
            .get(scriptname)
            .and_then(|b| b.events.get(event))
            .map(Vec::as_slice)
    }
}

/// Strips `//` line comments and `/* ... */` block comments while preserving newlines and strings.
fn strip_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            out.push(c);
            if c == '"' || c == '\n' {
                in_quotes = false;
            }
            continue;
        }
        if c == '"' {
            in_quotes = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for nc in chars.by_ref() {
                if nc == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(nc) = chars.next() {
                if nc == '\n' {
                    out.push('\n');
                } else if nc == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits a statement line into whitespace-separated tokens, respecting `"quoted strings"`.
fn split_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut tok = String::new();
            for nc in chars.by_ref() {
                if nc == '"' {
                    break;
                }
                tok.push(nc);
            }
            tokens.push(tok);
        } else {
            let mut tok = String::new();
            while let Some(&nc) = chars.peek() {
                if nc.is_whitespace() || nc == '"' {
                    break;
                }
                tok.push(nc);
                chars.next();
            }
            if !tok.is_empty() {
                tokens.push(tok);
            }
        }
    }
    tokens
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

impl MapScriptSim {
    fn new(bsp_entities: &[BspEntity]) -> Self {
        let mut entities = Vec::with_capacity(bsp_entities.len());
        let mut by_targetname: HashMap<String, Vec<usize>> = HashMap::new();

        for (idx, ent) in bsp_entities.iter().enumerate() {
            if let Some(tn) = ent
                .get("targetname")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
            {
                by_targetname.entry(tn).or_default().push(idx);
            }
            let scriptname = ent
                .get("scriptname")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase);
            let origin = ent.origin().filter(|v| v.is_finite()).unwrap_or(Vec3::ZERO);
            let uses_angles = class_uses_spawn_angles(ent);
            let angles = ent
                .angles()
                .filter(|a| uses_angles && a.is_finite())
                .unwrap_or(Vec3::ZERO);
            entities.push(SimEntity {
                scriptname,
                tag_model: entity_tag_model(ent),
                tagent: ent
                    .get("tagent")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase),
                origin,
                angles,
                has_angles: uses_angles,
                visible: initial_bsp_visibility(ent),
                removed: false,
                accums: [0; NUM_ACCUMS],
                tag_parent: None,
                train_parent: None,
                spline_end: None,
                angular_velocity: func_rotating_velocity(ent),
                rotation_start_ms: 0,
            });
        }

        let splines = SplinePaths::from_map_entities(
            bsp_entities
                .iter()
                .map(|e| e.properties.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
        );
        let mut spline_by_name = HashMap::with_capacity(splines.len());
        for i in 0..splines.len() {
            if let Some(path) = splines.path(i)
                && !path.name.is_empty()
            {
                spline_by_name
                    .entry(path.name.to_ascii_lowercase())
                    .or_insert(i);
            }
        }

        Self {
            entities,
            by_targetname,
            splines,
            spline_by_name,
            global_accums: [0; NUM_ACCUMS],
            gm_accums: [0; NUM_ACCUMS],
            actors: Vec::new(),
            actors_by_scriptname: HashMap::new(),
            total_steps: 0,
        }
    }

    fn run_spawn_phase(&mut self, script: &ParsedMapScript) {
        // Seed `game_manager` first (like `G_Script_ScriptEvent(&g_entities[ENTITYNUM_WORLD])`).
        if script.blocks.contains_key("game_manager") {
            let actor_idx = self.actors.len();
            self.actors.push(ScriptActor {
                entity_idx: None,
                scriptname: "game_manager".to_owned(),
                event: "spawn".to_owned(),
                pc: 0,
                wake_time_ms: 0,
                active: script.get_event("game_manager", "spawn").is_some(),
                steps: 0,
            });
            self.actors_by_scriptname
                .entry("game_manager".to_owned())
                .or_default()
                .push(actor_idx);
        }

        // Seed every BSP entity that has a matching block in the map script.
        for ent_idx in 0..self.entities.len() {
            let Some(sn) = self.entities[ent_idx].scriptname.clone() else {
                continue;
            };
            if !script.blocks.contains_key(&sn) {
                continue;
            }
            let has_spawn = script.get_event(&sn, "spawn").is_some();
            let actor_idx = self.actors.len();
            self.actors.push(ScriptActor {
                entity_idx: Some(ent_idx),
                scriptname: sn.clone(),
                event: "spawn".to_owned(),
                pc: 0,
                wake_time_ms: 0,
                active: has_spawn,
                steps: 0,
            });
            self.actors_by_scriptname
                .entry(sn)
                .or_default()
                .push(actor_idx);
        }

        // Discrete-event virtual-time loop: advance directly to the earliest waking actor.
        while self.total_steps < MAX_TOTAL_STEPS {
            let next_actor = self
                .actors
                .iter()
                .enumerate()
                .filter(|(_, a)| a.active && a.wake_time_ms <= MAX_SIM_TIME_MS)
                .min_by_key(|(idx, a)| (a.wake_time_ms, *idx))
                .map(|(idx, _)| idx);
            let Some(actor_idx) = next_actor else {
                break;
            };
            let now_ms = self.actors[actor_idx].wake_time_ms;
            self.run_actor(actor_idx, now_ms, script, 0);
        }
    }

    fn run_actor(
        &mut self,
        actor_idx: usize,
        now_ms: i32,
        script: &ParsedMapScript,
        depth: usize,
    ) -> ExecOutcome {
        let mut reset_called = false;
        loop {
            if self.total_steps >= MAX_TOTAL_STEPS
                || self.actors[actor_idx].steps >= MAX_ACTOR_STEPS
            {
                self.actors[actor_idx].active = false;
                return if reset_called {
                    ExecOutcome::ResetScript
                } else {
                    ExecOutcome::CompletedOrAborted
                };
            }
            let (scriptname, event, pc, ent_idx) = {
                let a = &self.actors[actor_idx];
                if !a.active {
                    return if reset_called {
                        ExecOutcome::ResetScript
                    } else {
                        ExecOutcome::CompletedOrAborted
                    };
                }
                (a.scriptname.clone(), a.event.clone(), a.pc, a.entity_idx)
            };
            if ent_idx.is_some_and(|i| self.entities[i].removed) {
                self.actors[actor_idx].active = false;
                return if reset_called {
                    ExecOutcome::ResetScript
                } else {
                    ExecOutcome::CompletedOrAborted
                };
            }
            let Some(stmts) = script.get_event(&scriptname, &event) else {
                self.actors[actor_idx].active = false;
                return if reset_called {
                    ExecOutcome::ResetScript
                } else {
                    ExecOutcome::CompletedOrAborted
                };
            };
            let Some(stmt) = stmts.get(pc) else {
                self.actors[actor_idx].active = false;
                return if reset_called {
                    ExecOutcome::ResetScript
                } else {
                    ExecOutcome::CompletedOrAborted
                };
            };

            self.actors[actor_idx].pc = pc + 1;
            self.actors[actor_idx].steps += 1;
            self.total_steps += 1;

            let Some(cmd_raw) = stmt.tokens.first() else {
                continue;
            };
            let cmd = cmd_raw.to_ascii_lowercase();
            let args = &stmt.tokens[1..];

            match cmd.as_str() {
                "wait" => {
                    let ms = args
                        .first()
                        .and_then(|s| s.parse::<i32>().ok())
                        .unwrap_or(0)
                        .max(0);
                    if ms > 0 {
                        self.actors[actor_idx].wake_time_ms = now_ms.saturating_add(ms);
                        return ExecOutcome::Suspended;
                    }
                }
                "resetscript" => {
                    reset_called = true;
                }
                "remove" => {
                    if let Some(i) = ent_idx {
                        self.entities[i].visible = false;
                        self.entities[i].removed = true;
                    }
                    self.actors[actor_idx].active = false;
                    return if reset_called {
                        ExecOutcome::ResetScript
                    } else {
                        ExecOutcome::CompletedOrAborted
                    };
                }
                "setstate" => {
                    if args.len() >= 2 {
                        let target = args[0].to_ascii_lowercase();
                        let state = args[1].to_ascii_lowercase();
                        let visible = match state.as_str() {
                            "default" => Some(true),
                            "invisible" | "underconstruction" => Some(false),
                            _ => None,
                        };
                        if let Some(vis) = visible
                            && let Some(indices) = self.by_targetname.get(&target)
                        {
                            for &i in indices {
                                if !self.entities[i].removed {
                                    self.entities[i].visible = vis;
                                }
                            }
                        }
                    }
                }
                "faceangles" => {
                    if let (Some(i), Some(pitch), Some(yaw), Some(roll)) = (
                        ent_idx,
                        args.first().and_then(|s| s.parse::<f32>().ok()),
                        args.get(1).and_then(|s| s.parse::<f32>().ok()),
                        args.get(2).and_then(|s| s.parse::<f32>().ok()),
                    ) && pitch.is_finite()
                        && yaw.is_finite()
                        && roll.is_finite()
                    {
                        self.entities[i].angles = Vec3::new(pitch, yaw, roll);
                        self.entities[i].has_angles = true;
                        let has_wait = args.iter().skip(3).any(|t| t.eq_ignore_ascii_case("wait"));
                        if has_wait {
                            let dur_ms = args
                                .get(3)
                                .and_then(|s| s.parse::<i32>().ok())
                                .unwrap_or(0)
                                .max(0);
                            if dur_ms > 0 {
                                self.actors[actor_idx].wake_time_ms = now_ms.saturating_add(dur_ms);
                                return ExecOutcome::Suspended;
                            }
                        }
                    }
                }
                "setrotation" => {
                    // `G_ScriptAction_SetRotation`: `apos` becomes `TR_LINEAR` from the current
                    // angles with `trDelta = (pitch, yaw, roll)` degrees per second.
                    if let Some(i) = ent_idx {
                        let e = &mut self.entities[i];
                        e.angular_velocity = Vec3::new(
                            parse_rotation_component(args.first()),
                            parse_rotation_component(args.get(1)),
                            parse_rotation_component(args.get(2)),
                        );
                        e.rotation_start_ms = now_ms;
                        e.has_angles = true;
                    }
                }
                "stoprotation" => {
                    // `G_ScriptAction_StopRotation`: freeze at the angles reached so far.
                    if let Some(i) = ent_idx {
                        let e = &mut self.entities[i];
                        let elapsed = now_ms.saturating_sub(e.rotation_start_ms).max(0) as f32;
                        let reached = e.angles + e.angular_velocity * (elapsed / 1000.0);
                        if reached.is_finite() {
                            e.angles = Vec3::new(
                                reached.x.rem_euclid(360.0),
                                reached.y.rem_euclid(360.0),
                                reached.z.rem_euclid(360.0),
                            );
                        }
                        e.angular_velocity = Vec3::ZERO;
                        e.has_angles = true;
                    }
                }
                "setposition" => {
                    if let (Some(i), Some(target)) = (ent_idx, args.first()) {
                        let key = target.to_ascii_lowercase();
                        if let Some(&marker_idx) =
                            self.by_targetname.get(&key).and_then(|v| v.first())
                        {
                            self.entities[i].origin = self.entities[marker_idx].origin;
                            self.entities[i].spline_end = None;
                        }
                    }
                }
                "gotomarker" => {
                    if let (Some(i), Some(target)) = (ent_idx, args.first()) {
                        let key = target.to_ascii_lowercase();
                        if let Some(&marker_idx) =
                            self.by_targetname.get(&key).and_then(|v| v.first())
                        {
                            let start = self.entities[i].origin;
                            let dest = self.entities[marker_idx].origin;
                            let delta = dest - start;
                            let dist = delta.length();
                            self.entities[i].origin = dest;
                            self.entities[i].spline_end = None;
                            if args
                                .iter()
                                .skip(1)
                                .any(|t| t.eq_ignore_ascii_case("turntotarget"))
                                && dist > 1e-4
                            {
                                self.entities[i].angles = vectoangles(delta);
                                self.entities[i].has_angles = true;
                            }
                            let has_wait =
                                args.iter().skip(1).any(|t| t.eq_ignore_ascii_case("wait"));
                            if has_wait {
                                let speed = args
                                    .get(1)
                                    .and_then(|s| s.parse::<f32>().ok())
                                    .unwrap_or(0.0);
                                let dur_ms = if speed > 1e-3 && dist.is_finite() {
                                    ((dist / speed) * 1000.0).round() as i32
                                } else {
                                    0
                                }
                                .max(0);
                                if dur_ms > 0 {
                                    self.actors[actor_idx].wake_time_ms =
                                        now_ms.saturating_add(dur_ms);
                                    return ExecOutcome::Suspended;
                                }
                            }
                        }
                    }
                }
                "followspline" | "followpath" => {
                    if let Some(i) = ent_idx {
                        let is_linear_path = cmd == "followpath";
                        if let Some(wait_ms) = self.exec_follow_spline(i, args, is_linear_path)
                            && wait_ms > 0
                        {
                            self.actors[actor_idx].wake_time_ms = now_ms.saturating_add(wait_ms);
                            return ExecOutcome::Suspended;
                        }
                    }
                }
                "attachtotag" => {
                    if let (Some(i), Some(parent_name), Some(tag_name)) =
                        (ent_idx, args.first(), args.get(1))
                    {
                        let key = parent_name.to_ascii_lowercase();
                        if let Some(&parent_idx) =
                            self.by_targetname.get(&key).and_then(|v| v.first())
                        {
                            self.entities[i].tag_parent = Some((parent_idx, tag_name.to_owned()));
                            // `G_ProcessTagConnect(ent, qtrue)`: attaching clears the child's own
                            // angles so it starts aligned with the parent tag (any subsequent
                            // `faceangles` then rotates relative to the tag).
                            self.entities[i].angles = Vec3::ZERO;
                            self.entities[i].has_angles = true;
                        }
                    }
                }
                "attatchtotrain" | "attachtotrain" => {
                    if let (Some(i), Some(parent_name), Some(len_str)) =
                        (ent_idx, args.first(), args.get(1))
                    {
                        let key = parent_name.to_ascii_lowercase();
                        if let (Some(&parent_idx), Ok(length)) = (
                            self.by_targetname.get(&key).and_then(|v| v.first()),
                            len_str.parse::<f32>(),
                        ) && length.is_finite()
                        {
                            self.entities[i].train_parent = Some((parent_idx, length));
                            self.entities[i].has_angles = true;
                        }
                    }
                }
                "accum" | "globalaccum" => {
                    let is_global = cmd == "globalaccum";
                    match self
                        .exec_accum(actor_idx, ent_idx, is_global, args, now_ms, script, depth)
                    {
                        AccumOutcome::Continue => {}
                        AccumOutcome::Abort => {
                            self.actors[actor_idx].active = false;
                            return if reset_called {
                                ExecOutcome::ResetScript
                            } else {
                                ExecOutcome::CompletedOrAborted
                            };
                        }
                        AccumOutcome::Suspended => return ExecOutcome::Suspended,
                        AccumOutcome::ResetScript => return ExecOutcome::ResetScript,
                    }
                }
                "trigger" if args.len() >= 2 => {
                    let target_sn = args[0].to_ascii_lowercase();
                    let action = args[1].to_ascii_lowercase();
                    let outcome =
                        self.exec_trigger(actor_idx, &target_sn, &action, now_ms, script, depth);
                    match outcome {
                        ExecOutcome::CompletedOrAborted => {}
                        ExecOutcome::Suspended => return ExecOutcome::Suspended,
                        ExecOutcome::ResetScript => return ExecOutcome::ResetScript,
                    }
                }
                _ => {}
            }
        }
    }

    fn exec_follow_spline(
        &mut self,
        ent_idx: usize,
        args: &[String],
        is_linear_path: bool,
    ) -> Option<i32> {
        // Syntax: `<0|1 | accum <n> | globalaccum <n>> <splinename> <speed> [wait] [length <f>]`
        let mut cursor = 0usize;
        let backwards = match args.get(cursor)?.to_ascii_lowercase().as_str() {
            "accum" => {
                let reg = args.get(cursor + 1)?.parse::<usize>().ok()?;
                cursor += 2;
                self.entities[ent_idx].accums.get(reg).copied().unwrap_or(0) != 0
            }
            "globalaccum" => {
                let reg = args.get(cursor + 1)?.parse::<usize>().ok()?;
                cursor += 2;
                self.global_accums.get(reg).copied().unwrap_or(0) != 0
            }
            raw => {
                let val = raw.parse::<i32>().ok()?;
                cursor += 1;
                val != 0
            }
        };

        let spline_name = args.get(cursor)?.to_ascii_lowercase();
        cursor += 1;
        let speed = args
            .get(cursor)
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(0.0);
        cursor += 1;

        let mut wait = false;
        let mut length = 0.0_f32;
        let mut roll_start = 0.0_f32;
        let mut roll_end = 0.0_f32;
        while cursor < args.len() {
            let tok = args[cursor].to_ascii_lowercase();
            match tok.as_str() {
                "wait" => {
                    wait = true;
                    cursor += 1;
                }
                "length" => {
                    if let Some(val) = args.get(cursor + 1).and_then(|s| s.parse::<f32>().ok())
                        && val.is_finite()
                    {
                        length = val;
                    }
                    cursor += 2;
                }
                "roll" => {
                    if let (Some(a), Some(b)) = (
                        args.get(cursor + 1).and_then(|s| s.parse::<f32>().ok()),
                        args.get(cursor + 2).and_then(|s| s.parse::<f32>().ok()),
                    ) && a.is_finite()
                        && b.is_finite()
                    {
                        roll_start = a;
                        roll_end = b;
                    }
                    cursor += 3;
                }
                _ => {
                    cursor += 1;
                }
            }
        }

        let &spline_idx = self.spline_by_name.get(&spline_name)?;
        let path = self.splines.path(spline_idx)?;
        let spline_path_signed = if backwards {
            -((spline_idx + 1) as i32)
        } else {
            (spline_idx + 1) as i32
        };
        let tr_type = if is_linear_path {
            TrajectoryType::LinearPath
        } else {
            TrajectoryType::Spline
        };
        let pos_tr = Trajectory {
            tr_type,
            tr_type_raw: tr_type.as_i32(),
            tr_time: 0,
            tr_duration: 1,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::ZERO,
        };
        let apos_tr = Trajectory {
            tr_type,
            tr_type_raw: tr_type.as_i32(),
            tr_time: 0,
            tr_duration: 1,
            tr_base: Vec3::new(length, roll_start, roll_end - roll_start),
            tr_delta: Vec3::ZERO,
        };
        if let Some(pos) = self.splines.evaluate(&pos_tr, 1, false, spline_path_signed)
            && pos.is_finite()
        {
            self.entities[ent_idx].origin = pos;
        }
        if let Some(ang) = self.splines.evaluate(&apos_tr, 1, true, spline_path_signed)
            && ang.is_finite()
        {
            self.entities[ent_idx].angles = ang;
            self.entities[ent_idx].has_angles = true;
        }
        self.entities[ent_idx].spline_end = Some(SplineEndState {
            spline_path_signed,
            is_linear_path,
            length,
        });

        if wait && speed > 1e-3 && path.length.is_finite() && path.length > 0.0 {
            Some(((path.length / speed) * 1000.0).round() as i32)
        } else {
            Some(0)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_accum(
        &mut self,
        actor_idx: usize,
        ent_idx: Option<usize>,
        is_global: bool,
        args: &[String],
        now_ms: i32,
        script: &ParsedMapScript,
        depth: usize,
    ) -> AccumOutcome {
        let Some(reg) = args.first().and_then(|s| s.parse::<usize>().ok()) else {
            return AccumOutcome::Continue;
        };
        if reg >= NUM_ACCUMS {
            return AccumOutcome::Continue;
        }
        let Some(op) = args.get(1).map(|s| s.to_ascii_lowercase()) else {
            return AccumOutcome::Continue;
        };
        let val = args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);

        let cur = if is_global {
            self.global_accums[reg]
        } else if let Some(i) = ent_idx {
            self.entities[i].accums[reg]
        } else {
            self.gm_accums[reg]
        };

        let mut next = cur;
        let mut outcome = AccumOutcome::Continue;
        match op.as_str() {
            "set" => next = val,
            "inc" => next = cur.saturating_add(val),
            "bitset" if (0..32).contains(&val) => next = cur | (1_i32 << val),
            "bitreset" if (0..32).contains(&val) => next = cur & !(1_i32 << val),
            "random" => next = 0,
            "abort_if_equal" if cur == val => outcome = AccumOutcome::Abort,
            "abort_if_not_equal" if cur != val => outcome = AccumOutcome::Abort,
            "abort_if_less_than" if cur < val => outcome = AccumOutcome::Abort,
            "abort_if_greater_than" if cur > val => outcome = AccumOutcome::Abort,
            "abort_if_bitset" if (0..32).contains(&val) && (cur & (1_i32 << val)) != 0 => {
                outcome = AccumOutcome::Abort;
            }
            "abort_if_not_bitset" if (0..32).contains(&val) && (cur & (1_i32 << val)) == 0 => {
                outcome = AccumOutcome::Abort;
            }
            "trigger_if_equal" if cur == val && args.len() >= 5 => {
                let target_sn = args[3].to_ascii_lowercase();
                let action = args[4].to_ascii_lowercase();
                match self.exec_trigger(actor_idx, &target_sn, &action, now_ms, script, depth) {
                    ExecOutcome::CompletedOrAborted => {}
                    ExecOutcome::Suspended => outcome = AccumOutcome::Suspended,
                    ExecOutcome::ResetScript => outcome = AccumOutcome::ResetScript,
                }
            }
            _ => {}
        }

        if is_global {
            self.global_accums[reg] = next;
        } else if let Some(i) = ent_idx {
            self.entities[i].accums[reg] = next;
        } else {
            self.gm_accums[reg] = next;
        }
        outcome
    }

    fn exec_trigger(
        &mut self,
        caller_actor_idx: usize,
        target_sn: &str,
        action: &str,
        now_ms: i32,
        script: &ParsedMapScript,
        depth: usize,
    ) -> ExecOutcome {
        if depth >= MAX_TRIGGER_DEPTH {
            return ExecOutcome::CompletedOrAborted;
        }
        let event_key = format!("trigger:{action}");
        let targets: Vec<usize> = if target_sn == "self" {
            vec![caller_actor_idx]
        } else if let Some(list) = self.actors_by_scriptname.get(target_sn) {
            list.clone()
        } else {
            return ExecOutcome::CompletedOrAborted;
        };

        let mut self_outcome = ExecOutcome::CompletedOrAborted;
        for target_idx in targets {
            let target_scriptname = self.actors[target_idx].scriptname.clone();
            if script.get_event(&target_scriptname, &event_key).is_none() {
                continue;
            }
            if target_idx == caller_actor_idx {
                // `G_ScriptAction_Trigger` on `self`: run inline and restore caller's
                // continuation unless `resetscript` or a `wait` suspension occurred.
                let saved_event = self.actors[caller_actor_idx].event.clone();
                let saved_pc = self.actors[caller_actor_idx].pc;
                self.actors[caller_actor_idx].event = event_key.clone();
                self.actors[caller_actor_idx].pc = 0;
                self.actors[caller_actor_idx].active = true;
                let outcome = self.run_actor(caller_actor_idx, now_ms, script, depth + 1);
                match outcome {
                    ExecOutcome::CompletedOrAborted => {
                        self.actors[caller_actor_idx].event = saved_event;
                        self.actors[caller_actor_idx].pc = saved_pc;
                        self.actors[caller_actor_idx].active = true;
                    }
                    ExecOutcome::Suspended => {
                        self_outcome = ExecOutcome::Suspended;
                    }
                    ExecOutcome::ResetScript => {
                        self_outcome = ExecOutcome::ResetScript;
                    }
                }
            } else {
                // Distinct target actor: interrupt and schedule its event at `now_ms`.
                self.actors[target_idx].event = event_key.clone();
                self.actors[target_idx].pc = 0;
                self.actors[target_idx].wake_time_ms = now_ms;
                self.actors[target_idx].active = true;
            }
        }
        self_outcome
    }

    fn resolve_final_states(&self, vfs: Option<&Vfs>) -> MapScriptInitialState {
        // 1. Resolve `attatchtotrain` (`EF_PATH_LINK`) linked cars using `SplinePaths`.
        let mut base_poses: Vec<(Vec3, Vec3, bool)> = self
            .entities
            .iter()
            .map(|e| (e.origin, e.angles, e.has_angles))
            .collect();

        let has_any_train = self.entities.iter().any(|e| e.train_parent.is_some());
        if has_any_train {
            let synthetic: Vec<EntityState> = self
                .entities
                .iter()
                .enumerate()
                .map(|(idx, e)| {
                    let mut es = EntityState {
                        number: idx as i32,
                        ..EntityState::default()
                    };
                    es.pos.tr_base = e.origin;
                    es.apos.tr_base = e.angles;
                    if let Some(sp) = e.spline_end
                        && sp.is_linear_path
                    {
                        es.pos.tr_type = TrajectoryType::LinearPath;
                        es.pos.tr_type_raw = TrajectoryType::LinearPath.as_i32();
                        es.pos.tr_time = 0;
                        es.pos.tr_duration = 1;
                        es.apos.tr_base.x = sp.length;
                        es.effect2_time = sp.spline_path_signed;
                    }
                    if let Some((parent_idx, car_len)) = e.train_parent {
                        es.e_flags |= EF_PATH_LINK;
                        es.torso_anim = parent_idx as i32;
                        es.angles2.x = car_len;
                    }
                    es
                })
                .collect();

            for (idx, es) in synthetic.iter().enumerate() {
                if es.e_flags & EF_PATH_LINK != 0
                    && let Some((origin, angles)) =
                        self.splines
                            .linked_entity_transform(es, 1, |n| synthetic.get(n as usize))
                    && origin.is_finite()
                    && angles.is_finite()
                {
                    base_poses[idx] = (origin, angles, true);
                }
            }
        }

        // 2. Resolve `attachtotag` chains (parents first, with cycle detection).
        let mut tag_cache = TagModelCache::default();
        let mut resolved_tag: Vec<Option<(Vec3, Vec3)>> = vec![None; self.entities.len()];
        let mut visiting = HashSet::new();
        for idx in 0..self.entities.len() {
            if self.entities[idx].tag_parent.is_some() {
                visiting.clear();
                let _ = self.resolve_tag_pose(
                    idx,
                    &base_poses,
                    vfs,
                    &mut tag_cache,
                    &mut resolved_tag,
                    &mut visiting,
                    0,
                );
            }
        }

        let entities = self
            .entities
            .iter()
            .enumerate()
            .map(|(idx, e)| {
                let (origin, angles, has_angles) = if let Some((o, a)) = resolved_tag[idx] {
                    (o, a, true)
                } else {
                    base_poses[idx]
                };
                // Tag / train children follow their parent's pose; only free movers spin.
                let free = resolved_tag[idx].is_none()
                    && e.tag_parent.is_none()
                    && e.train_parent.is_none();
                let angular_velocity = if free && e.angular_velocity.is_finite() {
                    e.angular_velocity
                } else {
                    Vec3::ZERO
                };
                ResolvedEntityState {
                    origin,
                    angles,
                    visible: e.visible && !e.removed,
                    has_angles,
                    angular_velocity,
                }
            })
            .collect();

        MapScriptInitialState { entities }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_tag_pose(
        &self,
        idx: usize,
        base_poses: &[(Vec3, Vec3, bool)],
        vfs: Option<&Vfs>,
        tag_cache: &mut TagModelCache,
        resolved: &mut [Option<(Vec3, Vec3)>],
        visiting: &mut HashSet<usize>,
        depth: usize,
    ) -> (Vec3, Vec3) {
        if let Some(pose) = resolved[idx] {
            return pose;
        }
        let own = (base_poses[idx].0, base_poses[idx].1);
        let Some((parent_idx, tag_name)) = &self.entities[idx].tag_parent else {
            return own;
        };
        let parent_idx = *parent_idx;
        if parent_idx == idx || depth >= MAX_ATTACH_DEPTH || !visiting.insert(idx) {
            return own;
        }
        let (parent_origin, parent_angles) = self.resolve_tag_pose(
            parent_idx,
            base_poses,
            vfs,
            tag_cache,
            resolved,
            visiting,
            depth + 1,
        );
        let tag = vfs.and_then(|v| self.lookup_entity_tag(parent_idx, tag_name, v, tag_cache));
        let pose = attach_to_tag(
            parent_origin,
            angles_to_axis(parent_angles),
            tag,
            own.1,
            false,
            false,
        );
        let pose = if pose.0.is_finite() && pose.1.is_finite() {
            pose
        } else {
            own
        };
        resolved[idx] = Some(pose);
        visiting.remove(&idx);
        pose
    }

    fn lookup_entity_tag(
        &self,
        entity_idx: usize,
        tag_name: &str,
        vfs: &Vfs,
        cache: &mut TagModelCache,
    ) -> Option<(Vec3, Mat3)> {
        let ent = self.entities.get(entity_idx)?;
        if let Some(path) = ent.tag_model.as_deref()
            && let Some(pose) = cache.lookup(vfs, path, tag_name)
        {
            return Some(pose);
        }
        if let Some(tagent_name) = ent.tagent.as_deref()
            && let Some(&te_idx) = self.by_targetname.get(tagent_name).and_then(|v| v.first())
            && let Some(path) = self
                .entities
                .get(te_idx)
                .and_then(|e| e.tag_model.as_deref())
            && let Some(pose) = cache.lookup(vfs, path, tag_name)
        {
            return Some(pose);
        }
        None
    }
}

/// Lightweight per-evaluation cache of `.md3`/`.mdc` models and sibling `.tag` files used while
/// resolving `attachtotag` chains.
#[derive(Default)]
struct TagModelCache {
    md3s: HashMap<String, Option<Md3Model>>,
    tag_files: HashMap<String, Option<TagFile>>,
}

impl TagModelCache {
    fn lookup(&mut self, vfs: &Vfs, model_path: &str, tag_name: &str) -> Option<(Vec3, Mat3)> {
        if tag_name.is_empty() {
            return None;
        }
        let key = model_path.to_ascii_lowercase();
        let md3 = self
            .md3s
            .entry(key)
            .or_insert_with(|| Md3Model::load_from_vfs(vfs, model_path).ok());
        if let Some(model) = md3.as_ref()
            && let Some(pose) = model.interpolate_tag_pose(tag_name, 0, 0, 0.0)
        {
            return Some((pose.origin, pose.axis));
        }
        let stem = model_path.rsplit_once('.').map_or(model_path, |(s, _)| s);
        let sibling = format!("{stem}.tag");
        let tag_key = sibling.to_ascii_lowercase();
        let tag_file = self
            .tag_files
            .entry(tag_key)
            .or_insert_with(|| TagFile::load_from_vfs(vfs, &sibling).ok());
        tag_file
            .as_ref()
            .and_then(|tf| tf.get(tag_name))
            .map(|p| (p.origin, p.axis))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ent(pairs: &[(&str, &str)]) -> BspEntity {
        BspEntity {
            properties: pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn faceangles_and_setstate_and_remove_apply_at_spawn() {
        let entities = vec![
            ent(&[
                ("classname", "script_mover"),
                ("scriptname", "truck"),
                ("targetname", "truck"),
                ("origin", "1144 -1160 -416"),
            ]),
            ent(&[
                ("classname", "misc_gamemodel"),
                ("scriptname", "gold_full_0"),
                ("targetname", "gold_full_0"),
                ("origin", "1616 -1504 -416"),
            ]),
            ent(&[
                ("classname", "script_mover"),
                ("scriptname", "lms_only"),
                ("targetname", "lms_only"),
                ("origin", "0 0 0"),
            ]),
        ];
        let script = r#"
            truck
            {
                spawn
                {
                    faceangles 0 90 0 50
                }
            }
            gold_full_0
            {
                spawn
                {
                    wait 500
                    setstate gold_full_0 invisible
                }
            }
            lms_only
            {
                spawn
                {
                    remove
                }
            }
        "#;

        let state = evaluate_entities_initial_state(&entities, Some(script), None);
        let truck = state.entity(0).unwrap();
        assert!(truck.visible);
        assert_eq!(truck.origin, Vec3::new(1144.0, -1160.0, -416.0));
        assert_eq!(truck.angles, Vec3::new(0.0, 90.0, 0.0));

        let gold = state.entity(1).unwrap();
        assert!(!gold.visible);

        let lms = state.entity(2).unwrap();
        assert!(!lms.visible);
    }

    #[test]
    fn followspline_and_attachtotag_chain_resolve_world_poses() {
        let entities = vec![
            ent(&[
                ("classname", "info_train_spline_main"),
                ("targetname", "spln1"),
                ("target", "spln2"),
                ("origin", "0 0 0"),
            ]),
            ent(&[
                ("classname", "info_train_spline_main"),
                ("targetname", "spln2"),
                ("target", "spln3"),
                ("origin", "0 100 0"),
            ]),
            ent(&[
                ("classname", "info_train_spline_main"),
                ("targetname", "spln3"),
                ("origin", "0 200 0"),
            ]),
            ent(&[
                ("classname", "script_mover"),
                ("scriptname", "tank"),
                ("targetname", "tank"),
                ("origin", "999 999 999"),
            ]),
            ent(&[
                ("classname", "misc_gamemodel"),
                ("scriptname", "tank_turret"),
                ("targetname", "tank_turret"),
                ("origin", "500 500 500"),
                ("angle", "180"),
            ]),
            ent(&[
                ("classname", "misc_gamemodel"),
                ("scriptname", "crate"),
                ("targetname", "crate"),
                ("origin", "500 500 500"),
            ]),
        ];
        let script = r#"
            tank
            {
                spawn
                {
                    wait 400
                    followspline 0 spln1 50000 length 32 wait
                }
            }
            tank_turret
            {
                spawn
                {
                    wait 500
                    attachtotag tank tag_turret
                }
            }
            crate
            {
                spawn
                {
                    wait 500
                    attachtotag tank tag_obj
                    faceangles 0 90 0 50
                }
            }
        "#;

        let state = evaluate_entities_initial_state(&entities, Some(script), None);
        let tank = state.entity(3).unwrap();
        assert!((tank.origin - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3);
        assert!((tank.angles.y - 90.0).abs() < 1e-2);

        // `attachtotag` clears `tank_turret`'s BSP `angle 180` so it faces with the tank (`90°`).
        let turret = state.entity(4).unwrap();
        assert!((turret.origin - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3);
        assert!((turret.angles.y - 90.0).abs() < 1e-2);

        // `crate` ran `faceangles 0 90 0 50` after `attachtotag`, rotating +90° from tank (`180°`).
        let crate_st = state.entity(5).unwrap();
        assert!((crate_st.origin - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3);
        assert!((crate_st.angles.y.abs() - 180.0).abs() < 1e-2);
    }

    #[test]
    fn resetscript_prevents_subsequent_branch_like_battery_doors() {
        let entities = vec![
            ent(&[
                ("classname", "target_script_trigger"),
                ("scriptname", "door_trig"),
                ("targetname", "door_trig"),
            ]),
            ent(&[
                ("classname", "script_mover"),
                ("scriptname", "door"),
                ("targetname", "door"),
                ("origin", "0 0 0"),
            ]),
            ent(&[
                ("classname", "path_corner"),
                ("targetname", "pc_closed"),
                ("origin", "10 0 0"),
            ]),
            ent(&[
                ("classname", "path_corner"),
                ("targetname", "pc_open"),
                ("origin", "100 0 0"),
            ]),
        ];
        let script = r#"
            door_trig
            {
                spawn
                {
                    accum 5 set 1
                    wait 100
                    trigger door_trig main
                }
                trigger main
                {
                    trigger door_trig up
                    trigger door_trig down
                }
                trigger up
                {
                    accum 5 abort_if_not_equal 1
                    resetscript
                    trigger door close
                    accum 5 set 0
                }
                trigger down
                {
                    accum 5 abort_if_not_equal 0
                    resetscript
                    trigger door open
                    accum 5 set 1
                }
            }
            door
            {
                trigger close
                {
                    gotomarker pc_closed 100 wait
                }
                trigger open
                {
                    gotomarker pc_open 100 wait
                }
            }
        "#;

        let state = evaluate_entities_initial_state(&entities, Some(script), None);
        assert_eq!(state.entity(1).unwrap().origin, Vec3::new(10.0, 0.0, 0.0));
    }

    #[test]
    fn bsp_spawnflags_hide_unbuilt_constructibles_and_brushmodels() {
        let entities = vec![
            ent(&[("classname", "func_constructible"), ("spawnflags", "4")]),
            ent(&[("classname", "func_constructible"), ("spawnflags", "5")]),
            ent(&[("classname", "func_brushmodel"), ("targetname", "stage1")]),
            ent(&[("classname", "script_mover"), ("spawnflags", "1")]),
            ent(&[("classname", "func_static"), ("spawnflags", "1")]),
        ];

        let state = evaluate_entities_initial_state(&entities, None, None);
        assert!(!state.entity(0).unwrap().visible);
        assert!(state.entity(1).unwrap().visible);
        assert!(!state.entity(2).unwrap().visible);
        assert!(!state.entity(3).unwrap().visible);
        assert!(!state.entity(4).unwrap().visible);
    }

    #[test]
    fn infinite_loop_script_terminates_cleanly() {
        let entities = vec![ent(&[
            ("classname", "script_mover"),
            ("scriptname", "spinner"),
            ("targetname", "spinner"),
        ])];
        let script = r#"
            spinner
            {
                spawn
                {
                    trigger self loop
                }
                trigger loop
                {
                    faceangles 0 90 0 1
                    trigger self loop
                }
            }
        "#;
        let state = evaluate_entities_initial_state(&entities, Some(script), None);
        assert_eq!(state.entity(0).unwrap().angles, Vec3::new(0.0, 90.0, 0.0));
    }

    #[test]
    fn setrotation_and_func_rotating_spin_like_battery_lighthouse_and_radar() {
        let entities = vec![
            ent(&[
                ("classname", "script_mover"),
                ("scriptname", "lighthouse_light"),
                ("targetname", "lighthouse_light"),
                ("model", "*63"),
                ("origin", "7424 -896 1563"),
            ]),
            ent(&[
                ("classname", "func_rotating"),
                ("scriptname", "radar_f_r"),
                ("model", "*49"),
                ("spawnflags", "1"),
                ("speed", "10"),
            ]),
            ent(&[
                ("classname", "func_rotating"),
                ("model", "*50"),
                ("spawnflags", "4"),
            ]),
            ent(&[
                ("classname", "script_mover"),
                ("scriptname", "fan"),
                ("model", "*59"),
            ]),
        ];
        let script = r#"
            lighthouse_light
            {
                spawn
                {
                    wait 100
                    setrotation 0 30 0
                }
            }
            fan
            {
                spawn
                {
                    setrotation 0 0 -600
                    wait 500
                    stoprotation
                }
            }
        "#;
        let state = evaluate_entities_initial_state(&entities, Some(script), None);
        let light = state.entity(0).unwrap();
        assert_eq!(light.angular_velocity, Vec3::new(0.0, 30.0, 0.0));
        assert!(light.has_angles);
        // `START_ON` `func_rotating` spins about yaw at its `speed`.
        assert_eq!(
            state.entity(1).unwrap().angular_velocity,
            Vec3::new(0.0, 10.0, 0.0)
        );
        // Not `START_ON`: stationary.
        assert_eq!(state.entity(2).unwrap().angular_velocity, Vec3::ZERO);
        // `stoprotation` freezes at the angle reached (-600 deg/s for 0.5 s = -300 = 60).
        let fan = state.entity(3).unwrap();
        assert_eq!(fan.angular_velocity, Vec3::ZERO);
        assert!((fan.angles.z - 60.0).abs() < 1e-3);
    }
}
