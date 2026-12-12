use std::collections::{BTreeMap, HashSet};

use glam::Vec3;

use super::{GmError, MAX_HEAP_VALUES};
use crate::bots::lifecycle::BotClass;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NativeFn {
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
    WeaponSetAvailability,
    WeaponSetTeamAvailability,
    WpSetWaypointFlag,
    RegionTriggerCreate,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum GmValue {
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
    pub(super) fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(f) => *f != 0.0 && !f.is_nan(),
            _ => true,
        }
    }

    pub(super) fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(f) if f.is_finite() => Some(*f),
            _ => None,
        }
    }

    pub(super) fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::Float(f) if f.is_finite() => Some(*f as i64),
            Self::Bool(b) => Some(i64::from(*b)),
            _ => None,
        }
    }

    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(super) fn to_key_string(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Int(n) => n.to_string(),
            Self::Float(f) => format!("{f}"),
            Self::Bool(b) => b.to_string(),
            Self::Null => "null".to_owned(),
            _ => String::new(),
        }
    }

    pub(super) fn to_display_string(&self) -> String {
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
pub(super) struct GmTable {
    pub(super) entries: BTreeMap<String, GmValue>,
    pub(super) next_index: i64,
}

#[derive(Debug, Clone, Default)]
pub(super) struct GmHeap {
    pub(super) tables: Vec<GmTable>,
    alloc_units: usize,
}

impl GmHeap {
    pub(super) fn charge(&mut self, units: usize) -> Result<(), GmError> {
        self.alloc_units = self.alloc_units.saturating_add(units);
        if self.alloc_units > MAX_HEAP_VALUES {
            Err(GmError::MemoryLimitExceeded)
        } else {
            Ok(())
        }
    }

    pub(super) fn new_table(&mut self) -> Result<usize, GmError> {
        self.charge(1)?;
        let id = self.tables.len();
        self.tables.push(GmTable::default());
        Ok(id)
    }

    pub(super) fn set(
        &mut self,
        table_id: usize,
        key: String,
        val: GmValue,
    ) -> Result<(), GmError> {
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

    pub(super) fn push_indexed(&mut self, table_id: usize, val: GmValue) -> Result<(), GmError> {
        let key = self
            .tables
            .get(table_id)
            .map_or(0, |t| t.next_index)
            .to_string();
        self.set(table_id, key, val)
    }

    pub(super) fn get(&self, table_id: usize, key: &str) -> GmValue {
        self.tables
            .get(table_id)
            .and_then(|t| t.entries.get(key))
            .cloned()
            .unwrap_or(GmValue::Null)
    }
}

#[derive(Debug, Clone)]
pub(super) struct CallFrame {
    pub(super) func_id: usize,
    pub(super) ip: usize,
    pub(super) locals: Vec<GmValue>,
    pub(super) this_val: GmValue,
}

#[derive(Debug, Clone)]
pub(super) struct GmThread {
    pub(super) frames: Vec<CallFrame>,
    pub(super) stack: Vec<GmValue>,
    pub(super) wake_ms: u64,
}

#[derive(Debug, Clone)]
pub(super) struct RegisteredTrigger {
    pub(super) raw_pattern: String,
    pub(super) norm_pattern: String,
    pub(super) callback: GmValue,
}

#[derive(Debug, Clone)]
pub(super) struct RegisteredRegion {
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
    pub(super) trigger_on_entity: Option<String>,
    pub(super) trigger_on_class: Option<BotClass>,
    pub(super) on_enter: Option<GmValue>,
    pub(super) on_exit: Option<GmValue>,
    pub(super) inside_entities: HashSet<i32>,
}
