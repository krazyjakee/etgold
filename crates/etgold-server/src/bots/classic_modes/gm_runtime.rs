//! Layer 2B sandboxed Omni-Bot `.gm` (GameMonkey Script) map-script compatibility runtime (#221).
//!
//! Executes the standard Omni-Bot ET `.gm` map-script subset under strict CPU, stack, memory,
//! thread, and string caps with zero FFI and zero `unsafe` code:
//! - `global Map`, `global OnMapLoad`, `global InitializeRoutes`, `OnTrigger`, `OnTriggerRegion`
//! - `SetAvailableMapGoals`, `SetGoalPriority`, `SetMapGoalProperties`, `SetGoalRole`,
//!   `ClearGoalRole`, `SetGoalGroup`
//! - `Util.MapDebugPrint`, `Util.ChangeSpawn`, `Util.ChangeSpawnForRole`, `Util.AddUsePoint`,
//!   `Util.SetMaxUsers`, `Util.SetMaxUsersInProgress`, `Util.SetMaxUsersInUse`,
//!   `Util.LimitToClass`, `Util.LimitToWeapon`, `Util.EnableGroup`, `Util.DisableGroup`,
//!   `Util.EnableGoal`, `Util.DisableGoal`, `Util.Routes`, `Util.SetGoalPosition`,
//!   `Util.SetGoalOffset`
//! - `Map.Routes`, `Map.Roles`, `WeaponTable`, `Server.MinClassCount`, `Wp.SetWaypointFlag`,
//!   `DynamicPathsUpdated`, `AABB`, `Vec3`/`Vector3`, and cooperative `sleep` / `thread` timers.
//!
//! Untrusted scripts cannot hang, OOM, or escape the sandbox; all violations terminate cleanly with
//! a bounded [`GmError`]. Pure Rust (Bevy-free), native id Tech 3 Z-up (`glam::Vec3`).

use std::collections::{BTreeMap, HashSet};

use glam::Vec3;
use thiserror::Error;

use super::map_script::normalize_match_text;
use super::roles::{BotRoleMask, RoleQuota};
use super::types::{GoalStance, GoalTeamMask};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;

mod compiler;
mod execution;
mod lexer;
mod native;
mod parser;
mod stdlib;
#[cfg(test)]
mod tests;

use compiler::{CompiledFunc, Compiler};

/// Maximum `.gm` source size accepted by the sandboxed parser (512 KiB).
pub const MAX_GM_SCRIPT_BYTES: usize = 512 * 1024;
/// Maximum lexical tokens permitted in one `.gm` script.
pub const MAX_GM_TOKENS: usize = 65_536;
/// Maximum parser AST nesting depth (guards against adversarial `((((...))))` inputs).
pub const MAX_GM_AST_DEPTH: usize = 48;
/// Maximum AST nodes allocated while parsing one `.gm` script.
pub const MAX_GM_AST_NODES: usize = 32_768;
/// Hard bytecode instruction step budget per `load` / `OnMapLoad` / `OnTrigger` / `tick` slice.
pub const MAX_VM_STEPS: usize = 50_000;
/// Hard cumulative heap allocation unit cap (tables, table entries, strings) across the VM.
pub const MAX_HEAP_VALUES: usize = 16_384;
/// Hard maximum byte length of any single VM string (prevents exponential `s = s + s` OOM).
pub const MAX_STRING_BYTES: usize = 4_096;
/// Maximum call frame nesting depth (guards against infinite recursion).
pub const MAX_STACK_DEPTH: usize = 32;
/// Maximum concurrent cooperative `thread(...)` fibers.
pub const MAX_THREADS: usize = 64;
/// Maximum [`GmCommand`] entries emitted during a single runtime invocation.
pub const MAX_COMMANDS_PER_STEP: usize = 2_048;
/// Maximum `OnTrigger` callbacks registered by one script.
pub const MAX_TRIGGERS: usize = 256;
/// Maximum `OnTriggerRegion` volumes registered by one script.
pub const MAX_TRIGGER_REGIONS: usize = 128;
/// Maximum retained `Util.MapDebugPrint` lines for telemetry/tests.
const MAX_DEBUG_MESSAGES: usize = 128;

/// Bounded error returned when an untrusted `.gm` script is malformed or breaches sandbox limits.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GmError {
    #[error(".gm script exceeds maximum size ({MAX_GM_SCRIPT_BYTES} bytes)")]
    ScriptTooLarge,
    #[error(".gm script exceeds maximum token count ({MAX_GM_TOKENS})")]
    TokenLimitExceeded,
    #[error(".gm parse error: {0}")]
    ParseError(String),
    #[error(".gm script exceeds maximum AST nesting depth ({MAX_GM_AST_DEPTH})")]
    AstDepthExceeded,
    #[error(".gm script exceeds maximum AST node budget ({MAX_GM_AST_NODES})")]
    AstNodeLimitExceeded,
    #[error(".gm execution exceeded VM step budget ({MAX_VM_STEPS} steps)")]
    StepLimitExceeded,
    #[error(".gm execution exceeded heap allocation budget ({MAX_HEAP_VALUES} units)")]
    MemoryLimitExceeded,
    #[error(".gm execution exceeded call stack depth ({MAX_STACK_DEPTH})")]
    StackOverflow,
    #[error(".gm script exceeded concurrent thread limit ({MAX_THREADS})")]
    ThreadLimitExceeded,
    #[error(".gm runtime error: {0}")]
    RuntimeError(String),
}

/// Concurrency cap target for `Util.SetMaxUsers*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GmMaxUsersMode {
    Both,
    InProgress,
    InUse,
}

/// Pure, side-effect-free gameplay command emitted by the sandboxed `.gm` VM and consumed by
/// [`super::stage_engine::StageProgressionEngine`].
#[derive(Debug, Clone, PartialEq)]
pub enum GmCommand {
    SetAvailableMapGoals {
        team: GoalTeamMask,
        available: bool,
        pattern: String,
    },
    SetGoalPriority {
        pattern: String,
        priority: f32,
        team: GoalTeamMask,
        class: Option<BotClass>,
    },
    SetGoalProperties {
        pattern: String,
        stance: Option<GoalStance>,
        min_camp_ms: Option<u32>,
        max_camp_ms: Option<u32>,
        radius: Option<f32>,
        role_priority_bonus: Option<f32>,
        aim_vectors: Vec<Vec3>,
    },
    SetGoalRole {
        pattern: String,
        roles: BotRoleMask,
    },
    ClearGoalRole {
        pattern: String,
        roles: BotRoleMask,
    },
    SetRoleQuotas {
        team: BotTeam,
        quotas: Vec<RoleQuota>,
    },
    ChangeSpawn {
        team: BotTeam,
        spawn_index: u8,
        role: Option<BotRoleMask>,
    },
    AddUsePoint {
        pattern: String,
        point: Vec3,
    },
    SetMaxUsers {
        pattern: String,
        count: usize,
        mode: GmMaxUsersMode,
    },
    LimitToClass {
        pattern: String,
        team: GoalTeamMask,
        classes: Vec<BotClass>,
    },
    LimitToWeapon {
        pattern: String,
        weapons: Vec<i32>,
    },
    SetGoalGroup {
        pattern: String,
        group: String,
    },
    SetGroupEnabled {
        group: String,
        team: GoalTeamMask,
        enabled: bool,
    },
    SetGoalPosition {
        pattern: String,
        pos: Vec3,
    },
    SetGoalOffset {
        pattern: String,
        offset: Vec3,
    },
    RegisterRouteBranch {
        goal_pattern: String,
        parent_node: Option<String>,
        target_node: String,
        weight: f32,
    },
    SetRouteNodeEnabled {
        node_name: String,
        enabled: bool,
    },
    SetNavGate {
        name: String,
        open: bool,
    },
    DynamicPathsUpdated,
    SetWeaponAvailability {
        team: Option<BotTeam>,
        class: Option<BotClass>,
        weapon_id: u8,
        available: bool,
    },
    SetMinClassCount {
        team: BotTeam,
        class: BotClass,
        min: usize,
    },
    MapDebugPrint {
        message: String,
    },
}

/// Optional metadata table passed as the `trigger` argument to `OnTrigger` callbacks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GmTriggerInfo {
    pub entity_num: Option<i32>,
    pub entity_name: Option<String>,
    pub action: String,
}

/// Live entity position snapshot tested against registered `OnTriggerRegion` AABBs.
#[derive(Debug, Clone, PartialEq)]
pub struct GmRegionEntity {
    pub entity_num: i32,
    pub name: String,
    pub team: BotTeam,
    pub class: Option<BotClass>,
    pub pos: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeFn {
    // Global Omni-Bot APIs
    OnTrigger,
    OnTriggerRegion,
    SetAvailableMapGoals,
    SetGoalPriority,
    SetMapGoalProperties,
    SetGoalRole,
    ClearGoalRole,
    SetGoalGroup,
    DynamicPathsUpdated,
    Aabb,
    Vec3Ctor,
    Sleep,
    Yield,
    Thread,
    Print,
    TableCount,
    GetEntName,
    GetEntTeam,
    GetEntClass,
    GetEntPosition,
    EntityIsValid,
    // Util.*
    UtilMapDebugPrint,
    UtilChangeSpawn,
    UtilChangeSpawnForRole,
    UtilAddUsePoint,
    UtilSetMaxUsers,
    UtilSetMaxUsersInProgress,
    UtilSetMaxUsersInUse,
    UtilLimitToClass,
    UtilLimitToWeapon,
    UtilLimitToTeam,
    UtilEnableGroup,
    UtilDisableGroup,
    UtilSetGroup,
    UtilEnableGoal,
    UtilDisableGoal,
    UtilRoutes,
    UtilSetGoalPosition,
    UtilSetGoalOffset,
    UtilClearRoleForGoals,
    UtilSetRoleForGoals,
    UtilNoOp,
    // WeaponTable.*
    WeaponSetAvailability,
    WeaponSetTeamAvailability,
    // Wp.*
    WpSetWaypointFlag,
    // RegionTrigger.*
    RegionTriggerCreate,
}

#[derive(Debug, Clone, PartialEq)]
enum GmValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Vec3(Vec3),
    Aabb {
        mins: Vec3,
        maxs: Vec3,
    },
    Table(usize),
    Func(usize),
    Native(NativeFn),
    Iter {
        entries: Vec<(GmValue, GmValue)>,
        cursor: usize,
    },
}

impl GmValue {
    fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(f) => *f != 0.0 && !f.is_nan(),
            _ => true,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(f) if f.is_finite() => Some(*f),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Float(f) if f.is_finite() => Some(*f as i64),
            Self::Bool(b) => Some(i64::from(*b)),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn to_key_string(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => format!("{f}"),
            Self::Bool(b) => b.to_string(),
            Self::Null => "null".to_owned(),
            _ => String::new(),
        }
    }

    fn to_display_string(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => format!("{f}"),
            Self::Str(s) => s.clone(),
            Self::Vec3(v) => format!("({:.1}, {:.1}, {:.1})", v.x, v.y, v.z),
            Self::Aabb { mins, maxs } => format!("AABB({mins:?}, {maxs:?})"),
            Self::Table(id) => format!("table#{id}"),
            Self::Func(id) => format!("func#{id}"),
            Self::Native(_) => "native_fn".to_owned(),
            Self::Iter { .. } => "iter".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct GmTable {
    entries: BTreeMap<String, GmValue>,
    next_index: i64,
}

#[derive(Debug, Clone, Default)]
struct GmHeap {
    tables: Vec<GmTable>,
    alloc_units: usize,
}

impl GmHeap {
    fn charge(&mut self, units: usize) -> Result<(), GmError> {
        self.alloc_units = self.alloc_units.saturating_add(units);
        if self.alloc_units > MAX_HEAP_VALUES {
            Err(GmError::MemoryLimitExceeded)
        } else {
            Ok(())
        }
    }

    fn new_table(&mut self) -> Result<usize, GmError> {
        self.charge(1)?;
        let id = self.tables.len();
        self.tables.push(GmTable::default());
        Ok(id)
    }

    fn set(&mut self, table_id: usize, key: String, val: GmValue) -> Result<(), GmError> {
        let is_new = self
            .tables
            .get(table_id)
            .is_some_and(|t| !t.entries.contains_key(&key));
        if is_new {
            self.charge(1)?;
        }
        if let Some(tbl) = self.tables.get_mut(table_id) {
            if let Ok(idx) = key.parse::<i64>()
                && idx >= tbl.next_index
            {
                tbl.next_index = idx.saturating_add(1);
            }
            tbl.entries.insert(key, val);
        }
        Ok(())
    }

    fn push_indexed(&mut self, table_id: usize, val: GmValue) -> Result<(), GmError> {
        let key = self
            .tables
            .get(table_id)
            .map_or(0, |t| t.next_index)
            .to_string();
        self.set(table_id, key, val)
    }

    fn get(&self, table_id: usize, key: &str) -> GmValue {
        self.tables
            .get(table_id)
            .and_then(|t| t.entries.get(key))
            .cloned()
            .unwrap_or(GmValue::Null)
    }
}

#[derive(Debug, Clone)]
struct CallFrame {
    func_id: usize,
    ip: usize,
    locals: Vec<GmValue>,
    this_val: GmValue,
}

#[derive(Debug, Clone)]
struct GmThread {
    frames: Vec<CallFrame>,
    stack: Vec<GmValue>,
    wake_ms: u64,
}

#[derive(Debug, Clone)]
struct RegisteredTrigger {
    raw_pattern: String,
    norm_pattern: String,
    callback: GmValue,
}

#[derive(Debug, Clone)]
struct RegisteredRegion {
    mins: Vec3,
    maxs: Vec3,
    trigger_on_entity: Option<String>,
    trigger_on_class: Option<BotClass>,
    on_enter: Option<GmValue>,
    on_exit: Option<GmValue>,
    inside_entities: HashSet<i32>,
}

/// Sandboxed Omni-Bot `.gm` runtime instance for one loaded map script.
#[derive(Debug, Clone)]
pub struct GmRuntime {
    funcs: Vec<CompiledFunc>,
    heap: GmHeap,
    globals: BTreeMap<String, GmValue>,
    threads: Vec<GmThread>,
    triggers: Vec<RegisteredTrigger>,
    regions: Vec<RegisteredRegion>,
    server_min_class_tables: [usize; 2],
    last_min_class: [[Option<usize>; 5]; 2],
    debug_messages: Vec<String>,
    map_loaded: bool,
}

impl GmRuntime {
    /// Parse, compile, and initialize an Omni-Bot `.gm` map script under strict sandbox caps.
    ///
    /// Executes top-level declarations (`global Map = { ... }`, `global OnMapLoad = ...`, etc.)
    /// without invoking `OnMapLoad` yet; call [`Self::run_on_map_load`] once the map is ready.
    pub fn load_script(source: &str) -> Result<Self, GmError> {
        let stmts = parser::parse(source)?;
        let funcs = Compiler::compile_program(&stmts)?;

        let mut rt = Self {
            funcs,
            heap: GmHeap::default(),
            globals: BTreeMap::new(),
            threads: Vec::new(),
            triggers: Vec::new(),
            regions: Vec::new(),
            server_min_class_tables: [0, 0],
            last_min_class: [[None; 5]; 2],
            debug_messages: Vec::new(),
            map_loaded: false,
        };
        rt.install_stdlib()?;

        // Execute top-level module body (`FuncId(0)`).
        let mut out_cmds = Vec::new();
        let mut steps = 0usize;
        let mut main_thread = rt.make_thread(0, GmValue::Null, &[])?;
        rt.run_thread(&mut main_thread, 0, &mut steps, &mut out_cmds)?;
        if !main_thread.frames.is_empty() && rt.threads.len() < MAX_THREADS {
            rt.threads.push(main_thread);
        }
        Ok(rt)
    }

    /// Invoke `global OnMapLoad` (and `global InitializeRoutes` if defined), extract `Map.Routes`,
    /// `Map.Roles`, and `Server.MinClassCount`, and return all emitted [`GmCommand`]s.
    pub fn run_on_map_load(&mut self, now_ms: u64) -> Result<Vec<GmCommand>, GmError> {
        let mut cmds = Vec::new();
        let mut steps = 0usize;

        if let Some(on_load) = self.globals.get("OnMapLoad").cloned()
            && matches!(on_load, GmValue::Func(_))
        {
            let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
            self.invoke_callback(on_load, map_this, &[], now_ms, &mut steps, &mut cmds)?;
        }

        if let Some(init_routes) = self.globals.get("InitializeRoutes").cloned()
            && matches!(init_routes, GmValue::Func(_))
        {
            let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
            self.invoke_callback(init_routes, map_this, &[], now_ms, &mut steps, &mut cmds)?;
        }

        // Extract declarative `Map.Routes` and `Map.Roles` if populated on `global Map`.
        if let Some(GmValue::Table(map_tid)) = self.globals.get("Map").cloned() {
            if let GmValue::Table(routes_tid) = self.heap.get(map_tid, "Routes") {
                self.extract_routes_table(routes_tid, &mut cmds);
            }
            if let GmValue::Table(roles_tid) = self.heap.get(map_tid, "Roles") {
                self.extract_roles_table(roles_tid, &mut cmds);
            }
        }

        // Run any threads spawned immediately during `OnMapLoad` whose wake time is `<= now_ms`.
        self.step_threads(now_ms, &mut steps, &mut cmds)?;
        self.sync_min_class_counts(&mut cmds);
        self.map_loaded = true;
        Ok(cmds)
    }

    /// Dispatch a server announcement or trigger string to every matching `OnTrigger` callback.
    pub fn dispatch_trigger(
        &mut self,
        trigger_text: &str,
        info: Option<&GmTriggerInfo>,
        now_ms: u64,
    ) -> Result<Vec<GmCommand>, GmError> {
        let norm = normalize_match_text(trigger_text);
        if norm.is_empty() {
            return Ok(Vec::new());
        }
        let matching: Vec<GmValue> = self
            .triggers
            .iter()
            .filter(|t| {
                !t.norm_pattern.is_empty()
                    && (t.norm_pattern == norm
                        || norm.contains(&t.norm_pattern)
                        || t.raw_pattern.eq_ignore_ascii_case(trigger_text.trim()))
            })
            .map(|t| t.callback.clone())
            .collect();

        if matching.is_empty() {
            return Ok(Vec::new());
        }

        let trig_table_id = self.heap.new_table()?;
        if let Some(ti) = info {
            if let Some(ent_num) = ti.entity_num {
                self.heap.set(
                    trig_table_id,
                    "Entity".to_owned(),
                    GmValue::Int(i64::from(ent_num)),
                )?;
            }
            if let Some(ref name) = ti.entity_name {
                self.heap.set(
                    trig_table_id,
                    "EntityName".to_owned(),
                    GmValue::Str(name.clone()),
                )?;
            }
            self.heap.set(
                trig_table_id,
                "Action".to_owned(),
                GmValue::Str(ti.action.clone()),
            )?;
        } else {
            self.heap.set(
                trig_table_id,
                "Action".to_owned(),
                GmValue::Str(trigger_text.to_owned()),
            )?;
        }

        let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
        let arg = GmValue::Table(trig_table_id);
        let mut cmds = Vec::new();
        let mut steps = 0usize;

        for cb in matching {
            self.invoke_callback(
                cb,
                map_this.clone(),
                std::slice::from_ref(&arg),
                now_ms,
                &mut steps,
                &mut cmds,
            )?;
        }
        self.step_threads(now_ms, &mut steps, &mut cmds)?;
        self.sync_min_class_counts(&mut cmds);
        Ok(cmds)
    }

    /// Check `entity` against every registered `OnTriggerRegion` AABB, firing `OnEnter` / `OnExit`
    /// transitions cleanly.
    pub fn observe_region_entity(
        &mut self,
        entity: &GmRegionEntity,
        now_ms: u64,
    ) -> Result<Vec<GmCommand>, GmError> {
        if self.regions.is_empty() {
            return Ok(Vec::new());
        }
        let mut callbacks: Vec<GmValue> = Vec::new();
        for reg in &mut self.regions {
            if let Some(req_class) = reg.trigger_on_class
                && entity.class != Some(req_class)
            {
                continue;
            }
            if let Some(ref req_ent) = reg.trigger_on_entity {
                let ent_low = entity.name.to_ascii_lowercase();
                let pat_low = req_ent.to_ascii_lowercase();
                if !ent_low.contains(&pat_low) {
                    continue;
                }
            }
            let inside_now = point_in_aabb(entity.pos, reg.mins, reg.maxs);
            let was_inside = reg.inside_entities.contains(&entity.entity_num);
            if inside_now && !was_inside {
                reg.inside_entities.insert(entity.entity_num);
                if let Some(ref cb) = reg.on_enter {
                    callbacks.push(cb.clone());
                }
            } else if !inside_now && was_inside {
                reg.inside_entities.remove(&entity.entity_num);
                if let Some(ref cb) = reg.on_exit {
                    callbacks.push(cb.clone());
                }
            }
        }

        if callbacks.is_empty() {
            return Ok(Vec::new());
        }

        let ent_tid = self.heap.new_table()?;
        self.heap.set(
            ent_tid,
            "_ent_num".to_owned(),
            GmValue::Int(i64::from(entity.entity_num)),
        )?;
        self.heap.set(
            ent_tid,
            "_name".to_owned(),
            GmValue::Str(entity.name.clone()),
        )?;
        self.heap.set(
            ent_tid,
            "_team".to_owned(),
            GmValue::Int(team_to_omnibot_id(entity.team)),
        )?;
        if let Some(cls) = entity.class {
            self.heap.set(
                ent_tid,
                "_class".to_owned(),
                GmValue::Int(class_to_omnibot_id(cls)),
            )?;
        }
        self.heap
            .set(ent_tid, "_pos".to_owned(), GmValue::Vec3(entity.pos))?;

        let map_this = self.globals.get("Map").cloned().unwrap_or(GmValue::Null);
        let arg = GmValue::Table(ent_tid);
        let mut cmds = Vec::new();
        let mut steps = 0usize;
        for cb in callbacks {
            self.invoke_callback(
                cb,
                map_this.clone(),
                std::slice::from_ref(&arg),
                now_ms,
                &mut steps,
                &mut cmds,
            )?;
        }
        self.step_threads(now_ms, &mut steps, &mut cmds)?;
        self.sync_min_class_counts(&mut cmds);
        Ok(cmds)
    }

    /// Advance cooperative `thread(...)` fibers whose `sleep(...)` timers have expired by `now_ms`.
    pub fn tick(&mut self, now_ms: u64) -> Result<Vec<GmCommand>, GmError> {
        if self.threads.is_empty() {
            return Ok(Vec::new());
        }
        let mut cmds = Vec::new();
        let mut steps = 0usize;
        self.step_threads(now_ms, &mut steps, &mut cmds)?;
        self.sync_min_class_counts(&mut cmds);
        Ok(cmds)
    }

    /// Number of active/sleeping cooperative threads currently tracked by the VM.
    #[inline]
    #[must_use]
    pub fn active_thread_count(&self) -> usize {
        self.threads.len()
    }

    /// Number of registered `OnTrigger` callbacks.
    #[inline]
    #[must_use]
    pub fn trigger_count(&self) -> usize {
        self.triggers.len()
    }

    /// Number of registered `OnTriggerRegion` volumes.
    #[inline]
    #[must_use]
    pub fn region_count(&self) -> usize {
        self.regions.len()
    }

    /// Messages logged via `Util.MapDebugPrint` / `print`.
    #[inline]
    #[must_use]
    pub fn debug_messages(&self) -> &[String] {
        &self.debug_messages
    }

    /// Returns `true` after [`Self::run_on_map_load`] has executed.
    #[inline]
    #[must_use]
    pub const fn is_map_loaded(&self) -> bool {
        self.map_loaded
    }
}

fn point_in_aabb(pos: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    (mins.x..=maxs.x).contains(&pos.x)
        && (mins.y..=maxs.y).contains(&pos.y)
        && (mins.z..=maxs.z).contains(&pos.z)
}

const fn team_to_omnibot_id(team: BotTeam) -> i64 {
    match team {
        BotTeam::Axis => 1,
        BotTeam::Allies => 2,
        BotTeam::Spectator => 0,
    }
}

const fn class_to_omnibot_id(class: BotClass) -> i64 {
    match class {
        BotClass::Soldier => 1,
        BotClass::Medic => 2,
        BotClass::Engineer => 3,
        BotClass::FieldOps => 4,
        BotClass::CovertOps => 5,
    }
}
