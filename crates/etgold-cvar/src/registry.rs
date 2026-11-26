//! Typed cvar registry with idTech3 flag enforcement, latching, cheats, and `.cfg` execution.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Bound;

use serde::{Deserialize, Serialize};

use crate::error::CvarError;
use crate::flags::CvarFlags;
use crate::info_string::InfoString;
use crate::parser::{ConfigCommand, MAX_VSTR_DEPTH, ParsedCommand, parse_cfg};

#[inline]
fn cmp_ascii_ci(a: &str, b: &str) -> Ordering {
    for (&ab, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        match ab.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase()) {
            Ordering::Equal => {}
            ord => return ord,
        }
    }
    a.len().cmp(&b.len())
}

#[repr(transparent)]
struct AsciiCiStr(str);

impl AsciiCiStr {
    #[inline]
    fn new(s: &str) -> &Self {
        // SAFETY: `AsciiCiStr` is `#[repr(transparent)]` over `str`.
        unsafe { &*(std::ptr::from_ref::<str>(s) as *const Self) }
    }

    #[inline]
    fn starts_with_ignore_ascii_case(&self, prefix: &str) -> bool {
        let a = self.0.as_bytes();
        let b = prefix.as_bytes();
        a.len() >= b.len() && a[..b.len()].eq_ignore_ascii_case(b)
    }
}

impl PartialEq for AsciiCiStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for AsciiCiStr {}

impl PartialOrd for AsciiCiStr {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AsciiCiStr {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        cmp_ascii_ci(&self.0, &other.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
struct AsciiCiString(String);

impl AsciiCiString {
    fn new_lower(s: &str) -> Self {
        Self(s.to_ascii_lowercase())
    }
}

impl Borrow<AsciiCiStr> for AsciiCiString {
    #[inline]
    fn borrow(&self) -> &AsciiCiStr {
        AsciiCiStr::new(&self.0)
    }
}

impl PartialEq for AsciiCiString {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for AsciiCiString {}

impl PartialOrd for AsciiCiString {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AsciiCiString {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        cmp_ascii_ci(&self.0, &other.0)
    }
}

/// A single console variable (cvar) in the idTech3 / Wolfenstein: Enemy Territory model.
///
/// Every cvar stores its canonical string representation alongside its default (`reset_value`),
/// optional pending `latched_value`, idTech3 [`CvarFlags`], and modification tracking state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "CvarSerde")]
pub struct Cvar {
    name: String,
    value: String,
    reset_value: String,
    latched_value: Option<String>,
    flags: CvarFlags,
    modified: bool,
    modification_count: u64,
    #[serde(skip_serializing)]
    cached_i32: i32,
    #[serde(skip_serializing)]
    cached_f32: f32,
    #[serde(skip_serializing)]
    cached_bool: bool,
}

#[derive(Deserialize)]
struct CvarSerde {
    name: String,
    value: String,
    reset_value: String,
    latched_value: Option<String>,
    flags: CvarFlags,
    modified: bool,
    modification_count: u64,
}

impl From<CvarSerde> for Cvar {
    fn from(raw: CvarSerde) -> Self {
        let (cached_i32, cached_f32, cached_bool) = parse_cached_values(&raw.value);
        Self {
            name: raw.name,
            value: raw.value,
            reset_value: raw.reset_value,
            latched_value: raw.latched_value,
            flags: raw.flags,
            modified: raw.modified,
            modification_count: raw.modification_count,
            cached_i32,
            cached_f32,
            cached_bool,
        }
    }
}

impl PartialEq for Cvar {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.value == other.value
            && self.reset_value == other.reset_value
            && self.latched_value == other.latched_value
            && self.flags == other.flags
            && self.modified == other.modified
            && self.modification_count == other.modification_count
    }
}

impl Eq for Cvar {}

impl Cvar {
    fn new_inner(
        name: String,
        value: String,
        reset_value: String,
        flags: CvarFlags,
        modified: bool,
        modification_count: u64,
    ) -> Self {
        let (cached_i32, cached_f32, cached_bool) = parse_cached_values(&value);
        Self {
            name,
            value,
            reset_value,
            latched_value: None,
            flags,
            modified,
            modification_count,
            cached_i32,
            cached_f32,
            cached_bool,
        }
    }

    fn set_value(&mut self, value: String) {
        let (cached_i32, cached_f32, cached_bool) = parse_cached_values(&value);
        self.value = value;
        self.cached_i32 = cached_i32;
        self.cached_f32 = cached_f32;
        self.cached_bool = cached_bool;
    }

    fn set_value_str(&mut self, value: &str) {
        let (cached_i32, cached_f32, cached_bool) = parse_cached_values(value);
        value.clone_into(&mut self.value);
        self.cached_i32 = cached_i32;
        self.cached_f32 = cached_f32;
        self.cached_bool = cached_bool;
    }

    /// Returns the cvar's canonical name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the current active string value.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Alias for [`Self::value`].
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// Parses the current value as an `i32` (falling back to truncating float parse or `0`,
    /// matching idTech3 numeric cvar semantics).
    #[must_use]
    pub fn as_i32(&self) -> i32 {
        self.cached_i32
    }

    /// Parses the current value as an `f32` (defaulting to `0.0` if non-numeric).
    #[must_use]
    pub fn as_f32(&self) -> f32 {
        self.cached_f32
    }

    /// Interprets the current value as a boolean (`"0"`, `""`, `"false"` -> `false`;
    /// `"true"` or any non-zero number -> `true`).
    #[must_use]
    pub fn as_bool(&self) -> bool {
        self.cached_bool
    }

    /// Returns the default/reset string value.
    #[must_use]
    pub fn reset_value(&self) -> &str {
        &self.reset_value
    }

    /// Returns the pending latched value, if any.
    #[must_use]
    pub fn latched_value(&self) -> Option<&str> {
        self.latched_value.as_deref()
    }

    /// Returns the cvar's [`CvarFlags`].
    #[must_use]
    pub fn flags(&self) -> CvarFlags {
        self.flags
    }

    /// Returns `true` if this cvar has been modified since creation or the last clear.
    #[must_use]
    pub fn is_modified(&self) -> bool {
        self.modified
    }

    /// Returns the monotonically increasing count of active value changes.
    #[must_use]
    pub fn modification_count(&self) -> u64 {
        self.modification_count
    }
}

/// Flags whose addition or removal affects `archive_cfg` / `archive_cfg_with` output.
const ARCHIVE_AFFECTING_FLAGS: CvarFlags = CvarFlags::ARCHIVE
    .union(CvarFlags::NODEFAULT)
    .union(CvarFlags::UNSAFE)
    .union(CvarFlags::TEMP);

/// Case-insensitive registry of typed Wolfenstein: Enemy Territory cvars.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CvarRegistry {
    cvars: BTreeMap<AsciiCiString, Cvar>,
    cheats_enabled: bool,
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    archive_generation: u64,
}

impl CvarRegistry {
    /// Creates an empty `CvarRegistry` with cheats disabled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonically increasing counter incremented whenever any cvar is registered,
    /// modified, reset, or removed.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Monotonically increasing counter incremented whenever any `CvarFlags::ARCHIVE` cvar is
    /// registered, modified, latched, reset, or removed.
    #[must_use]
    pub fn archive_generation(&self) -> u64 {
        self.archive_generation
    }

    /// Returns whether `CvarFlags::CHEAT` cvars may currently be modified.
    #[must_use]
    pub fn cheats_enabled(&self) -> bool {
        self.cheats_enabled
    }

    /// Enables or disables cheat-protected cvars.
    ///
    /// When cheats are disabled (`enabled == false`), all `CvarFlags::CHEAT` cvars
    /// are immediately reset to their default `reset_value` and have pending latched
    /// values cleared (matching idTech3 `Cvar_SetCheatState`).
    pub fn set_cheats_enabled(&mut self, enabled: bool) {
        self.cheats_enabled = enabled;
        if !enabled {
            let mut changed = false;
            let mut archive_changed = false;
            for cvar in self.cvars.values_mut() {
                if cvar.flags.contains(CvarFlags::CHEAT) {
                    let had_latched = cvar.latched_value.take().is_some();
                    let value_changed = cvar.value != cvar.reset_value;
                    if value_changed {
                        let reset = cvar.reset_value.clone();
                        cvar.set_value(reset);
                        cvar.modified = true;
                        cvar.modification_count += 1;
                        changed = true;
                    }
                    if (value_changed || had_latched) && cvar.flags.contains(CvarFlags::ARCHIVE) {
                        archive_changed = true;
                    }
                }
            }
            if changed {
                self.generation = self.generation.wrapping_add(1);
            }
            if archive_changed {
                self.archive_generation = self.archive_generation.wrapping_add(1);
            }
        }
    }

    /// Registers a string cvar with its default value and flags (matching idTech3 `Cvar_Get`).
    ///
    /// If the cvar already exists (for example, pre-created via `set` / `apply_cfg`),
    /// its flags are merged, `reset_value` is updated, any pending latched value is applied,
    /// and `ROM` / `CHEAT` constraints are enforced.
    pub fn register(
        &mut self,
        name: &str,
        default_value: &str,
        flags: CvarFlags,
    ) -> Result<&Cvar, CvarError> {
        validate_cvar_name(name)?;
        if flags.intersects(CvarFlags::INFO_MASK) && !InfoString::is_valid_value(default_value) {
            return Err(CvarError::InvalidInfoValue {
                key: name.to_string(),
                value: default_value.to_string(),
            });
        }

        let cheats_enabled = self.cheats_enabled;
        let key_ref = AsciiCiStr::new(name);
        if self.cvars.contains_key(key_ref) {
            let generation = &mut self.generation;
            let archive_generation = &mut self.archive_generation;
            let cvar = self.cvars.get_mut(key_ref).expect("key checked above");
            let prev_flags = cvar.flags;
            if cvar.flags.contains(CvarFlags::USER_CREATED)
                && !flags.contains(CvarFlags::USER_CREATED)
            {
                cvar.flags.remove(CvarFlags::USER_CREATED);
                name.clone_into(&mut cvar.name);
            }
            // Servers cannot mark engine-registered cvars as SERVER_CREATED, and an
            // engine registration clears the mark (`Cvar_Get`).
            let mut flags = flags;
            if cvar.flags.contains(CvarFlags::SERVER_CREATED) {
                if !flags.contains(CvarFlags::SERVER_CREATED) {
                    cvar.flags.remove(CvarFlags::SERVER_CREATED);
                }
            } else {
                flags.remove(CvarFlags::SERVER_CREATED);
            }
            cvar.flags |= flags;
            let reset_changed = cvar.reset_value != default_value;
            default_value.clone_into(&mut cvar.reset_value);

            let mut changed = false;
            if let Some(latched) = cvar.latched_value.take()
                && latched != cvar.value
            {
                cvar.set_value(latched);
                cvar.modified = true;
                cvar.modification_count += 1;
                changed = true;
            }

            let must_reset = cvar.flags.contains(CvarFlags::ROM)
                || (cvar.flags.contains(CvarFlags::CHEAT) && !cheats_enabled)
                || (cvar.flags.intersects(CvarFlags::INFO_MASK)
                    && !InfoString::is_valid_value(&cvar.value));

            if must_reset {
                cvar.latched_value = None;
                if cvar.value != cvar.reset_value {
                    let reset = cvar.reset_value.clone();
                    cvar.set_value(reset);
                    cvar.modified = true;
                    cvar.modification_count += 1;
                    changed = true;
                }
            }

            if changed {
                *generation = generation.wrapping_add(1);
            }
            let archive_flags_changed =
                (cvar.flags ^ prev_flags).intersects(ARCHIVE_AFFECTING_FLAGS);
            if cvar.flags.contains(CvarFlags::ARCHIVE)
                && (changed || archive_flags_changed || reset_changed)
            {
                *archive_generation = archive_generation.wrapping_add(1);
            }

            Ok(cvar)
        } else {
            self.generation = self.generation.wrapping_add(1);
            if flags.contains(CvarFlags::ARCHIVE) {
                self.archive_generation = self.archive_generation.wrapping_add(1);
            }
            let key = AsciiCiString::new_lower(name);
            let cvar = self.cvars.entry(key).or_insert_with(|| {
                Cvar::new_inner(
                    name.to_string(),
                    default_value.to_string(),
                    default_value.to_string(),
                    flags,
                    false,
                    0,
                )
            });
            Ok(cvar)
        }
    }

    /// Registers an `i32` cvar with its default value and flags.
    pub fn register_i32(
        &mut self,
        name: &str,
        default_value: i32,
        flags: CvarFlags,
    ) -> Result<&Cvar, CvarError> {
        self.register(name, &default_value.to_string(), flags)
    }

    /// Registers an `f32` cvar with its default value and flags.
    pub fn register_f32(
        &mut self,
        name: &str,
        default_value: f32,
        flags: CvarFlags,
    ) -> Result<&Cvar, CvarError> {
        self.register(name, &default_value.to_string(), flags)
    }

    /// Registers a `bool` cvar (`"1"` / `"0"`) with its default value and flags.
    pub fn register_bool(
        &mut self,
        name: &str,
        default_value: bool,
        flags: CvarFlags,
    ) -> Result<&Cvar, CvarError> {
        self.register(name, bool_to_quake_str(default_value), flags)
    }

    /// Looks up a cvar by name (ASCII case-insensitive).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Cvar> {
        self.cvars.get(AsciiCiStr::new(name))
    }

    /// Returns a cvar's current string value (ASCII case-insensitive).
    #[must_use]
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.get(name).map(Cvar::value)
    }

    /// Returns a cvar's current value parsed as `i32` (ASCII case-insensitive).
    #[must_use]
    pub fn get_i32(&self, name: &str) -> Option<i32> {
        self.get(name).map(Cvar::as_i32)
    }

    /// Returns a cvar's current value parsed as `f32` (ASCII case-insensitive).
    #[must_use]
    pub fn get_f32(&self, name: &str) -> Option<f32> {
        self.get(name).map(Cvar::as_f32)
    }

    /// Returns a cvar's current value parsed as `bool` (ASCII case-insensitive).
    #[must_use]
    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.get(name).map(Cvar::as_bool)
    }

    /// Sets a cvar's string value, enforcing `ROM`, `INIT`, `CHEAT`, `LATCH`, and `InfoString` rules.
    ///
    /// If the cvar does not exist yet, creates it with `CvarFlags::USER_CREATED`.
    pub fn set(&mut self, name: &str, value: &str) -> Result<&Cvar, CvarError> {
        self.set_internal(name, value, CvarFlags::empty(), false)
    }

    /// Sets a cvar to an `i32` value.
    pub fn set_i32(&mut self, name: &str, value: i32) -> Result<&Cvar, CvarError> {
        self.set(name, &value.to_string())
    }

    /// Sets a cvar to an `f32` value.
    pub fn set_f32(&mut self, name: &str, value: f32) -> Result<&Cvar, CvarError> {
        self.set(name, &value.to_string())
    }

    /// Sets a cvar to a `bool` value (`"1"` or `"0"`).
    pub fn set_bool(&mut self, name: &str, value: bool) -> Result<&Cvar, CvarError> {
        self.set(name, bool_to_quake_str(value))
    }

    /// Sets a cvar and merges `extra_flags` onto it (used by `seta`, `sets`, `setu`).
    pub fn set_with_flags(
        &mut self,
        name: &str,
        value: &str,
        extra_flags: CvarFlags,
    ) -> Result<&Cvar, CvarError> {
        self.set_internal(name, value, extra_flags, false)
    }

    /// `setl <name> <value>`: sets a cvar like `set`, then marks it `CvarFlags::LATCH`, so the
    /// first assignment of a new cvar takes effect immediately and later edits wait for the
    /// subsystem restart (`vid_restart`, `snd_restart`, `net_restart`).
    pub fn set_latched(&mut self, name: &str, value: &str) -> Result<&Cvar, CvarError> {
        self.set_internal(name, value, CvarFlags::empty(), false)?;
        self.add_flags(name, CvarFlags::LATCH);
        self.get(name)
            .ok_or_else(|| CvarError::NotFound(name.to_string()))
    }

    /// Merges `flags` onto an existing cvar without touching its value, returning `true` when
    /// the cvar exists. Used for engine policies applied after registration (for example
    /// marking crash-sensitive display cvars `CvarFlags::UNSAFE`).
    pub fn add_flags(&mut self, name: &str, flags: CvarFlags) -> bool {
        let Some(cvar) = self.cvars.get_mut(AsciiCiStr::new(name)) else {
            return false;
        };
        let prev_flags = cvar.flags;
        cvar.flags |= flags;
        if cvar.flags.contains(CvarFlags::ARCHIVE)
            && (cvar.flags ^ prev_flags).intersects(ARCHIVE_AFFECTING_FLAGS)
        {
            self.archive_generation = self.archive_generation.wrapping_add(1);
        }
        true
    }

    /// Applies the pending latched values of every cvar whose name matches `filter`, returning
    /// the names of cvars whose active values changed (a subsystem restart such as
    /// `net_restart` re-registering only its own cvars).
    pub fn apply_latched_matching(&mut self, mut filter: impl FnMut(&str) -> bool) -> Vec<String> {
        let mut applied = Vec::new();
        let mut archive_changed = false;
        for cvar in self.cvars.values_mut() {
            if cvar.latched_value.is_none() || !filter(&cvar.name) {
                continue;
            }
            if let Some(latched) = cvar.latched_value.take()
                && latched != cvar.value
            {
                cvar.set_value(latched);
                cvar.modified = true;
                cvar.modification_count += 1;
                if cvar.flags.contains(CvarFlags::ARCHIVE) {
                    archive_changed = true;
                }
                applied.push(cvar.name.clone());
            }
        }
        if !applied.is_empty() {
            self.generation = self.generation.wrapping_add(1);
        }
        if archive_changed {
            self.archive_generation = self.archive_generation.wrapping_add(1);
        }
        applied
    }

    /// Sets a cvar unconditionally, bypassing `ROM`, `INIT`, `CHEAT`, and `LATCH` protections
    /// (used for startup CLI `+set` arguments and engine/server synchronization).
    pub fn force_set(&mut self, name: &str, value: &str) -> Result<&Cvar, CvarError> {
        self.set_internal(name, value, CvarFlags::empty(), true)
    }

    fn set_internal(
        &mut self,
        name: &str,
        value: &str,
        extra_flags: CvarFlags,
        force: bool,
    ) -> Result<&Cvar, CvarError> {
        validate_cvar_name(name)?;
        let cheats_enabled = self.cheats_enabled;
        let key_ref = AsciiCiStr::new(name);

        if self.cvars.contains_key(key_ref) {
            let generation = &mut self.generation;
            let archive_generation = &mut self.archive_generation;
            let cvar = self.cvars.get_mut(key_ref).expect("key checked above");
            if !force {
                if cvar.flags.contains(CvarFlags::ROM) {
                    return Err(CvarError::ReadOnly(cvar.name.clone()));
                }
                if cvar.flags.contains(CvarFlags::INIT) {
                    return Err(CvarError::WriteProtected(cvar.name.clone()));
                }
                if cvar.flags.contains(CvarFlags::CHEAT) && !cheats_enabled {
                    return Err(CvarError::CheatProtected(cvar.name.clone()));
                }
            }

            let prev_flags = cvar.flags;
            let combined_flags = cvar.flags | extra_flags;
            if combined_flags.intersects(CvarFlags::INFO_MASK) && !InfoString::is_valid_value(value)
            {
                return Err(CvarError::InvalidInfoValue {
                    key: cvar.name.clone(),
                    value: value.to_string(),
                });
            }
            cvar.flags = combined_flags;
            let archive_flags_changed =
                (cvar.flags ^ prev_flags).intersects(ARCHIVE_AFFECTING_FLAGS);

            if !force && cvar.flags.contains(CvarFlags::LATCH) {
                let next_latched = if cvar.value == value {
                    None
                } else {
                    Some(value)
                };
                let latched_changed = cvar.latched_value.as_deref() != next_latched;
                cvar.latched_value = next_latched.map(str::to_owned);
                if cvar.flags.contains(CvarFlags::ARCHIVE)
                    && (latched_changed || archive_flags_changed)
                {
                    *archive_generation = archive_generation.wrapping_add(1);
                }
                return Ok(cvar);
            }

            let had_latched = cvar.latched_value.take().is_some();
            let value_changed = cvar.value != value;
            if value_changed {
                cvar.set_value_str(value);
                cvar.modified = true;
                cvar.modification_count += 1;
                *generation = generation.wrapping_add(1);
            }
            if cvar.flags.contains(CvarFlags::ARCHIVE)
                && (value_changed || had_latched || archive_flags_changed)
            {
                *archive_generation = archive_generation.wrapping_add(1);
            }
            Ok(cvar)
        } else {
            let flags = extra_flags | CvarFlags::USER_CREATED;
            if flags.intersects(CvarFlags::INFO_MASK) && !InfoString::is_valid_value(value) {
                return Err(CvarError::InvalidInfoValue {
                    key: name.to_string(),
                    value: value.to_string(),
                });
            }
            self.generation = self.generation.wrapping_add(1);
            if flags.contains(CvarFlags::ARCHIVE) {
                self.archive_generation = self.archive_generation.wrapping_add(1);
            }
            let key = AsciiCiString::new_lower(name);
            let cvar = self.cvars.entry(key).or_insert_with(|| {
                Cvar::new_inner(
                    name.to_string(),
                    value.to_string(),
                    value.to_string(),
                    flags,
                    true,
                    1,
                )
            });
            Ok(cvar)
        }
    }

    /// Resets a single cvar back to its default `reset_value`.
    ///
    /// Respects `ROM` and `INIT` protection; latched cvars latch the reset value if
    /// it differs from the currently active value.
    pub fn reset(&mut self, name: &str) -> Result<&Cvar, CvarError> {
        let generation = &mut self.generation;
        let archive_generation = &mut self.archive_generation;
        let Some(cvar) = self.cvars.get_mut(AsciiCiStr::new(name)) else {
            return Err(CvarError::NotFound(name.to_string()));
        };

        if cvar.flags.contains(CvarFlags::ROM) {
            return Err(CvarError::ReadOnly(cvar.name.clone()));
        }
        if cvar.flags.contains(CvarFlags::INIT) {
            return Err(CvarError::WriteProtected(cvar.name.clone()));
        }

        if cvar.flags.contains(CvarFlags::LATCH) {
            let next_latched = if cvar.value == cvar.reset_value {
                None
            } else {
                Some(cvar.reset_value.as_str())
            };
            let latched_changed = cvar.latched_value.as_deref() != next_latched;
            cvar.latched_value = next_latched.map(str::to_owned);
            if latched_changed && cvar.flags.contains(CvarFlags::ARCHIVE) {
                *archive_generation = archive_generation.wrapping_add(1);
            }
            return Ok(cvar);
        }

        let had_latched = cvar.latched_value.take().is_some();
        let value_changed = cvar.value != cvar.reset_value;
        if value_changed {
            let reset = cvar.reset_value.clone();
            cvar.set_value(reset);
            cvar.modified = true;
            cvar.modification_count += 1;
            *generation = generation.wrapping_add(1);
        }
        if (value_changed || had_latched) && cvar.flags.contains(CvarFlags::ARCHIVE) {
            *archive_generation = archive_generation.wrapping_add(1);
        }
        Ok(cvar)
    }

    /// `Cvar_SetSafe`: a forced write from a restricted source (the cgame / server-enforced
    /// `sv_cvar` rules), refused for `PROTECTED` cvars as well as `ROM` and `INIT` cvars
    /// (except server-managed `SYSTEMINFO` / `SERVER_CREATED` cvars updated by `CS_SYSTEMINFO`).
    /// Unknown cvars are created (`USER_CREATED`).
    pub fn set_safe(&mut self, name: &str, value: &str) -> Result<&Cvar, CvarError> {
        if let Some(cvar) = self.get(name) {
            let flags = cvar.flags();
            if flags.contains(CvarFlags::PROTECTED) {
                return Err(CvarError::Protected(cvar.name().to_string()));
            }
            let server_managed =
                flags.intersects(CvarFlags::SYSTEMINFO | CvarFlags::SERVER_CREATED);
            if !server_managed {
                if flags.contains(CvarFlags::ROM) {
                    return Err(CvarError::ReadOnly(cvar.name().to_string()));
                }
                if flags.contains(CvarFlags::INIT) {
                    return Err(CvarError::WriteProtected(cvar.name().to_string()));
                }
            }
        }
        self.force_set(name, value)
    }

    /// Sets a cvar from an untrusted source: a server's `systeminfo` (`CL_SystemInfoChanged`
    /// with `Cvar_SetSafe`).
    ///
    /// Unknown cvars are created as `SERVER_CREATED | ROM`. Existing cvars must be
    /// `SYSTEMINFO`, `SERVER_CREATED` or `USER_CREATED` and never `PROTECTED`; the write is
    /// forced past `ROM`/`INIT`/`CHEAT`/`LATCH` like the engine's `Cvar_Set`.
    pub fn set_from_server(&mut self, name: &str, value: &str) -> Result<&Cvar, CvarError> {
        let Some(flags) = self.get(name).map(Cvar::flags) else {
            return self.register(name, value, CvarFlags::SERVER_CREATED | CvarFlags::ROM);
        };
        if flags.contains(CvarFlags::PROTECTED) {
            return Err(CvarError::Protected(name.to_string()));
        }
        let settable = CvarFlags::SYSTEMINFO | CvarFlags::SERVER_CREATED | CvarFlags::USER_CREATED;
        if !flags.intersects(settable) {
            return Err(CvarError::ServerNotAllowed(name.to_string()));
        }
        self.force_set(name, value)
    }

    /// Removes a cvar from the registry, returning it.
    pub fn remove(&mut self, name: &str) -> Option<Cvar> {
        let removed = self.cvars.remove(AsciiCiStr::new(name))?;
        self.generation = self.generation.wrapping_add(1);
        if removed.flags.contains(CvarFlags::ARCHIVE) {
            self.archive_generation = self.archive_generation.wrapping_add(1);
        }
        Some(removed)
    }

    /// `unset`: removes a `USER_CREATED` cvar (`Cvar_Unset_f`).
    pub fn unset(&mut self, name: &str) -> Result<Cvar, CvarError> {
        let flags = self
            .get(name)
            .map(Cvar::flags)
            .ok_or_else(|| CvarError::NotFound(name.to_string()))?;
        if !flags.contains(CvarFlags::USER_CREATED) {
            return Err(CvarError::NotUserCreated(name.to_string()));
        }
        self.remove(name)
            .ok_or_else(|| CvarError::NotFound(name.to_string()))
    }

    /// `cvar_trim`: removes every `USER_CREATED` cvar, returning their names.
    pub fn trim_user_created(&mut self) -> Vec<String> {
        let mut removed = Vec::new();
        let mut archive_removed = false;
        self.cvars.retain(|_, cvar| {
            let user = cvar.flags.contains(CvarFlags::USER_CREATED);
            if user {
                if cvar.flags.contains(CvarFlags::ARCHIVE) {
                    archive_removed = true;
                }
                removed.push(cvar.name.clone());
            }
            !user
        });
        if !removed.is_empty() {
            self.generation = self.generation.wrapping_add(1);
        }
        if archive_removed {
            self.archive_generation = self.archive_generation.wrapping_add(1);
        }
        removed
    }

    /// `cvar_restart` (`Cvar_Restart`): removes user-created cvars and resets the rest
    /// (see [`Self::reset_all`]). Returns the removed cvar names.
    pub fn restart(&mut self) -> Vec<String> {
        let removed = self.trim_user_created();
        self.reset_all();
        removed
    }

    /// Resets all mutable cvars to their default values (`cvar_restart`), skipping
    /// `ROM`, `INIT`, and `NORESTART` cvars.
    pub fn reset_all(&mut self) {
        let protected = CvarFlags::ROM | CvarFlags::INIT | CvarFlags::NORESTART;
        let mut changed = false;
        let mut archive_changed = false;
        for cvar in self.cvars.values_mut() {
            if cvar.flags.intersects(protected) {
                continue;
            }
            let had_latched = cvar.latched_value.take().is_some();
            let value_changed = cvar.value != cvar.reset_value;
            if value_changed {
                let reset = cvar.reset_value.clone();
                cvar.set_value(reset);
                cvar.modified = true;
                cvar.modification_count += 1;
                changed = true;
            }
            if (value_changed || had_latched) && cvar.flags.contains(CvarFlags::ARCHIVE) {
                archive_changed = true;
            }
        }
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
        if archive_changed {
            self.archive_generation = self.archive_generation.wrapping_add(1);
        }
    }

    /// Applies all pending latched values across the registry, returning the names of
    /// cvars whose active values changed.
    pub fn apply_latched(&mut self) -> Vec<String> {
        let mut applied = Vec::new();
        let mut archive_changed = false;
        for cvar in self.cvars.values_mut() {
            if let Some(latched) = cvar.latched_value.take()
                && latched != cvar.value
            {
                cvar.set_value(latched);
                cvar.modified = true;
                cvar.modification_count += 1;
                if cvar.flags.contains(CvarFlags::ARCHIVE) {
                    archive_changed = true;
                }
                applied.push(cvar.name.clone());
            }
        }
        if !applied.is_empty() {
            self.generation = self.generation.wrapping_add(1);
        }
        if archive_changed {
            self.archive_generation = self.archive_generation.wrapping_add(1);
        }
        applied
    }

    /// Applies the pending latched value for a single named cvar, returning `true` if
    /// its active value changed.
    pub fn apply_latched_cvar(&mut self, name: &str) -> bool {
        let generation = &mut self.generation;
        let archive_generation = &mut self.archive_generation;
        let Some(cvar) = self.cvars.get_mut(AsciiCiStr::new(name)) else {
            return false;
        };
        if let Some(latched) = cvar.latched_value.take()
            && latched != cvar.value
        {
            cvar.set_value(latched);
            cvar.modified = true;
            cvar.modification_count += 1;
            *generation = generation.wrapping_add(1);
            if cvar.flags.contains(CvarFlags::ARCHIVE) {
                *archive_generation = archive_generation.wrapping_add(1);
            }
            return true;
        }
        false
    }

    /// Clears the `modified` flag on a named cvar, returning `true` if the cvar existed.
    pub fn clear_modified(&mut self, name: &str) -> bool {
        let Some(cvar) = self.cvars.get_mut(AsciiCiStr::new(name)) else {
            return false;
        };
        cvar.modified = false;
        true
    }

    /// Clears the `modified` flag on all registered cvars.
    pub fn clear_all_modified(&mut self) {
        for cvar in self.cvars.values_mut() {
            cvar.modified = false;
        }
    }

    /// Returns `true` if a cvar with the given name exists (ASCII case-insensitive).
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.cvars.contains_key(AsciiCiStr::new(name))
    }

    /// Returns the total number of registered cvars.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cvars.len()
    }

    /// Returns `true` if no cvars are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cvars.is_empty()
    }

    /// Iterates over all registered cvars in deterministic case-insensitive alphabetical order.
    pub fn iter(&self) -> impl Iterator<Item = &Cvar> {
        self.cvars.values()
    }

    /// Builds an [`InfoString`] containing all cvars matching any bit in `mask`.
    #[must_use]
    pub fn info_string_for_flags(&self, mask: CvarFlags) -> InfoString {
        let mut info = InfoString::new();
        for cvar in self.cvars.values() {
            if cvar.flags.intersects(mask)
                && let Err(err) = info.set(&cvar.name, &cvar.value)
            {
                tracing::warn!(
                    cvar = %cvar.name,
                    error = %err,
                    "skipping cvar while building InfoString"
                );
            }
        }
        info
    }

    /// Builds the client `userinfo` [`InfoString`] from all `CvarFlags::USERINFO` cvars.
    #[must_use]
    pub fn userinfo_string(&self) -> InfoString {
        self.info_string_for_flags(CvarFlags::USERINFO)
    }

    /// Builds the server `serverinfo` [`InfoString`] from all `CvarFlags::SERVERINFO` cvars.
    #[must_use]
    pub fn serverinfo_string(&self) -> InfoString {
        self.info_string_for_flags(CvarFlags::SERVERINFO)
    }

    /// Builds the `systeminfo` [`InfoString`] from all `CvarFlags::SYSTEMINFO` cvars.
    #[must_use]
    pub fn systeminfo_string(&self) -> InfoString {
        self.info_string_for_flags(CvarFlags::SYSTEMINFO)
    }

    /// Builds the `wolfinfo` [`InfoString`] from all `CvarFlags::WOLFINFO` cvars.
    #[must_use]
    pub fn wolfinfo_string(&self) -> InfoString {
        self.info_string_for_flags(CvarFlags::WOLFINFO)
    }

    /// Serializes all `CvarFlags::ARCHIVE` (and non-`TEMP`) cvars as `seta <name> "<value>"` lines.
    ///
    /// If a cvar has a pending latched value, the latched value is written so changes persist
    /// across restarts (matching idTech3 `Cvar_WriteVariables`).
    #[must_use]
    pub fn archive_cfg(&self) -> String {
        self.archive_cfg_with(false)
    }

    /// `Cvar_WriteVariables`: like [`Self::archive_cfg`], but cvars equal to their default
    /// (case-insensitive) are skipped when they are `NODEFAULT` or `nodefaults` is set
    /// (`writeconfig -nd`), and `UNSAFE` cvars get a trailing `unsafe` marker.
    #[must_use]
    pub fn archive_cfg_with(&self, nodefaults: bool) -> String {
        let mut out = String::new();
        for cvar in self.cvars.values() {
            if !cvar.flags.contains(CvarFlags::ARCHIVE) || cvar.flags.contains(CvarFlags::TEMP) {
                continue;
            }
            let val = cvar.latched_value.as_deref().unwrap_or(&cvar.value);
            if (nodefaults || cvar.flags.contains(CvarFlags::NODEFAULT))
                && val.eq_ignore_ascii_case(&cvar.reset_value)
            {
                continue;
            }
            out.push_str("seta ");
            out.push_str(&cvar.name);
            out.push_str(" \"");
            for ch in val.chars() {
                if !matches!(ch, '"' | '\r' | '\n') {
                    out.push(ch);
                }
            }
            out.push('"');
            if cvar.flags.contains(CvarFlags::UNSAFE) {
                out.push_str(" unsafe");
            }
            out.push('\n');
        }
        out
    }

    /// Returns sorted canonical cvar names matching `prefix` (ASCII case-insensitive),
    /// for interactive console tab-completion. `NOTABCOMPLETE` cvars are skipped.
    #[must_use]
    pub fn complete_prefix(&self, prefix: &str) -> Vec<&str> {
        let start = AsciiCiStr::new(prefix);
        self.cvars
            .range::<AsciiCiStr, _>((Bound::Included(start), Bound::Unbounded))
            .take_while(|(key, _)| AsciiCiStr::new(&key.0).starts_with_ignore_ascii_case(prefix))
            .filter(|(_, cvar)| !cvar.flags.contains(CvarFlags::NOTABCOMPLETE))
            .map(|(_, cvar)| cvar.name.as_str())
            .collect()
    }

    /// Expands a `vstr` cvar into its flattened sequence of [`ConfigCommand`]s,
    /// returning [`CvarError::VstrRecursionLimit`] on cycles or depth overflow.
    pub fn expand_vstr(&self, name: &str) -> Result<Vec<ConfigCommand>, CvarError> {
        self.expand_vstr_with_max_depth(name, MAX_VSTR_DEPTH)
    }

    /// Expands a `vstr` cvar with an explicit maximum recursion depth.
    pub fn expand_vstr_with_max_depth(
        &self,
        name: &str,
        max_depth: usize,
    ) -> Result<Vec<ConfigCommand>, CvarError> {
        let mut active = Vec::new();
        let mut out = Vec::new();
        self.expand_vstr_recursive(name, 0, max_depth, &mut active, &mut out)?;
        Ok(out)
    }

    fn expand_vstr_recursive(
        &self,
        name: &str,
        depth: usize,
        max_depth: usize,
        active: &mut Vec<String>,
        out: &mut Vec<ConfigCommand>,
    ) -> Result<(), CvarError> {
        if depth >= max_depth || active.iter().any(|a| a.eq_ignore_ascii_case(name)) {
            return Err(CvarError::VstrRecursionLimit {
                name: name.to_string(),
                max_depth,
            });
        }
        let Some(cvar) = self.cvars.get(AsciiCiStr::new(name)) else {
            return Err(CvarError::NotFound(name.to_string()));
        };
        let script = cvar.value.clone();
        active.push(name.to_owned());
        for cmd in parse_cfg(&script) {
            match cmd {
                ConfigCommand::Vstr { name: nested } => {
                    self.expand_vstr_recursive(&nested, depth + 1, max_depth, active, out)?;
                }
                other => out.push(other),
            }
        }
        active.pop();
        Ok(())
    }

    /// Parses and applies `.cfg` text (such as `etconfig.cfg`) to this registry.
    ///
    /// - `set`, `seta`, `sets`, and `setu` mutate cvars in-place (logging warnings on
    ///   protected cvars without panicking).
    /// - `vstr` expands referenced cvar scripts dynamically with cycle and depth guards.
    /// - All remaining non-cvar commands (`Bind`, `Unbind`, `UnbindAll`, `Exec`, `Generic`,
    ///   including those expanded from `vstr`) are returned in execution order.
    ///
    /// Because the returned commands run only after every cvar line has been applied, use
    /// [`Self::apply_cfg_with`] when non-cvar commands must observe file order.
    pub fn apply_cfg(&mut self, cfg_text: &str) -> Vec<ParsedCommand> {
        let mut remaining = Vec::new();
        self.apply_cfg_with(cfg_text, |_, cmd| remaining.push(cmd));
        remaining
    }

    /// Applies `.cfg` text in strict file order.
    ///
    /// Cvar commands (`set`/`seta`/`sets`/`setu`/`vstr`) are applied like [`Self::apply_cfg`];
    /// every other command is handed to `on_command` at its position in the script, with the
    /// registry reflecting exactly the lines that precede it.
    pub fn apply_cfg_with(
        &mut self,
        cfg_text: &str,
        mut on_command: impl FnMut(&mut Self, ParsedCommand),
    ) {
        let mut active_vstrs = Vec::new();
        self.apply_commands(parse_cfg(cfg_text), 0, &mut active_vstrs, &mut on_command);
    }

    fn apply_commands(
        &mut self,
        commands: Vec<ConfigCommand>,
        depth: usize,
        active_vstrs: &mut Vec<String>,
        on_command: &mut dyn FnMut(&mut Self, ParsedCommand),
    ) {
        for cmd in commands {
            match cmd {
                ConfigCommand::Set { name, value } => {
                    if let Err(err) = self.set(&name, &value) {
                        tracing::warn!(cvar = %name, error = %err, "failed to apply `set`");
                    }
                }
                ConfigCommand::SetA { name, value } => {
                    if let Err(err) = self.set_with_flags(&name, &value, CvarFlags::ARCHIVE) {
                        tracing::warn!(cvar = %name, error = %err, "failed to apply `seta`");
                    }
                }
                ConfigCommand::SetS { name, value } => {
                    if let Err(err) = self.set_with_flags(&name, &value, CvarFlags::SERVERINFO) {
                        tracing::warn!(cvar = %name, error = %err, "failed to apply `sets`");
                    }
                }
                ConfigCommand::SetU { name, value } => {
                    if let Err(err) = self.set_with_flags(&name, &value, CvarFlags::USERINFO) {
                        tracing::warn!(cvar = %name, error = %err, "failed to apply `setu`");
                    }
                }
                ConfigCommand::SetL { name, value } => {
                    if let Err(err) = self.set_latched(&name, &value) {
                        tracing::warn!(cvar = %name, error = %err, "failed to apply `setl`");
                    }
                }
                ConfigCommand::Vstr { name } => {
                    if depth >= MAX_VSTR_DEPTH
                        || active_vstrs.iter().any(|a| a.eq_ignore_ascii_case(&name))
                    {
                        tracing::warn!(
                            cvar = %name,
                            max_depth = MAX_VSTR_DEPTH,
                            "skipping recursive or cyclic `vstr` expansion"
                        );
                        continue;
                    }
                    let Some(script) = self
                        .cvars
                        .get(AsciiCiStr::new(&name))
                        .map(|c| c.value.clone())
                    else {
                        tracing::warn!(cvar = %name, "unknown cvar referenced by `vstr`");
                        continue;
                    };
                    active_vstrs.push(name);
                    self.apply_commands(parse_cfg(&script), depth + 1, active_vstrs, on_command);
                    active_vstrs.pop();
                }
                other => on_command(self, other),
            }
        }
    }
}

fn validate_cvar_name(name: &str) -> Result<(), CvarError> {
    if name.is_empty()
        || name
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '\\' | '"' | ';'))
    {
        return Err(CvarError::InvalidName(name.to_string()));
    }
    Ok(())
}

fn bool_to_quake_str(v: bool) -> &'static str {
    if v { "1" } else { "0" }
}

fn parse_cached_values(s: &str) -> (i32, f32, bool) {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("false") {
        return (0, 0.0, false);
    }
    if trimmed.eq_ignore_ascii_case("true") {
        return (0, 0.0, true);
    }
    let parsed_i32 = trimmed.parse::<i32>().ok();
    let parsed_f32 = trimmed.parse::<f32>().ok();
    let cached_i32 = parsed_i32.unwrap_or_else(|| parsed_f32.map_or(0, |f| f as i32));
    let cached_f32 = parsed_f32.unwrap_or(0.0);
    let cached_bool = if let Some(i) = parsed_i32 {
        i != 0
    } else if let Some(f) = parsed_f32 {
        f != 0.0
    } else {
        false
    };
    (cached_i32, cached_f32, cached_bool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_register_get_set_and_case_insensitive_lookup() {
        let mut reg = CvarRegistry::new();
        reg.register("name", "ETPlayer", CvarFlags::ARCHIVE | CvarFlags::USERINFO)
            .unwrap();
        reg.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
        reg.register_f32("sensitivity", 2.5, CvarFlags::ARCHIVE)
            .unwrap();
        reg.register_bool("cg_drawGun", true, CvarFlags::ARCHIVE)
            .unwrap();

        assert_eq!(reg.len(), 4);
        assert_eq!(reg.get_str("NAME"), Some("ETPlayer"));
        assert_eq!(reg.get_i32("CG_FOV"), Some(90));
        assert!((reg.get_f32("Sensitivity").unwrap() - 2.5).abs() < 1e-6);
        assert_eq!(reg.get_bool("cg_drawgun"), Some(true));

        assert!(!reg.get("cg_fov").unwrap().is_modified());
        assert_eq!(reg.get("cg_fov").unwrap().modification_count(), 0);

        reg.set_i32("CG_FOV", 105).unwrap();
        assert_eq!(reg.get_i32("cg_fov"), Some(105));
        assert!(reg.get("cg_fov").unwrap().is_modified());
        assert_eq!(reg.get("cg_fov").unwrap().modification_count(), 1);

        // Setting the same value again must not re-dirty or bump modification_count.
        assert!(reg.clear_modified("cg_fov"));
        assert!(!reg.get("cg_fov").unwrap().is_modified());
        reg.set_i32("cg_fov", 105).unwrap();
        assert!(!reg.get("cg_fov").unwrap().is_modified());
        assert_eq!(reg.get("cg_fov").unwrap().modification_count(), 1);

        reg.set_f32("sensitivity", 1.75).unwrap();
        assert!((reg.get_f32("sensitivity").unwrap() - 1.75).abs() < 1e-6);

        reg.set_bool("cg_drawGun", false).unwrap();
        assert_eq!(reg.get_bool("cg_drawGun"), Some(false));
        assert_eq!(reg.get_str("cg_drawGun"), Some("0"));
    }

    #[test]
    fn rom_init_cheat_and_reset_protection() {
        let mut reg = CvarRegistry::new();
        reg.register("version", "ET 2.60b", CvarFlags::ROM).unwrap();
        reg.register("fs_game", "etmain", CvarFlags::INIT).unwrap();
        reg.register_i32("r_showtris", 0, CvarFlags::CHEAT).unwrap();
        reg.register_i32("com_hunkmegs", 128, CvarFlags::NORESTART)
            .unwrap();
        reg.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();

        assert_eq!(
            reg.set("version", "hacked"),
            Err(CvarError::ReadOnly("version".into()))
        );
        assert_eq!(
            reg.reset("version"),
            Err(CvarError::ReadOnly("version".into()))
        );

        assert_eq!(
            reg.set("fs_game", "legacy"),
            Err(CvarError::WriteProtected("fs_game".into()))
        );
        assert_eq!(
            reg.reset("fs_game"),
            Err(CvarError::WriteProtected("fs_game".into()))
        );

        // force_set bypasses ROM/INIT/CHEAT.
        reg.force_set("fs_game", "legacy").unwrap();
        assert_eq!(reg.get_str("fs_game"), Some("legacy"));

        // Cheat cvar blocked when cheats disabled.
        assert!(!reg.cheats_enabled());
        assert_eq!(
            reg.set_i32("r_showtris", 1),
            Err(CvarError::CheatProtected("r_showtris".into()))
        );

        // Enabling cheats allows modifying CHEAT cvars; disabling resets them.
        reg.set_cheats_enabled(true);
        reg.set_i32("r_showtris", 1).unwrap();
        assert_eq!(reg.get_i32("r_showtris"), Some(1));

        reg.set_cheats_enabled(false);
        assert_eq!(reg.get_i32("r_showtris"), Some(0));

        // reset_all skips NORESTART, INIT, and ROM cvars.
        reg.set_i32("com_hunkmegs", 256).unwrap();
        reg.set_i32("cg_fov", 110).unwrap();
        reg.reset_all();
        assert_eq!(reg.get_i32("cg_fov"), Some(90));
        assert_eq!(reg.get_i32("com_hunkmegs"), Some(256));
        assert_eq!(reg.get_str("fs_game"), Some("legacy"));
    }

    #[test]
    fn latched_cvar_lifecycle_and_archive_cfg() {
        let mut reg = CvarRegistry::new();
        reg.register_i32("r_mode", 4, CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        reg.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
        reg.register_i32("temp_var", 1, CvarFlags::ARCHIVE | CvarFlags::TEMP)
            .unwrap();

        // Setting a LATCH cvar keeps current value and stores latched_value.
        reg.set_i32("r_mode", 6).unwrap();
        assert_eq!(reg.get_i32("r_mode"), Some(4));
        assert_eq!(reg.get("r_mode").unwrap().latched_value(), Some("6"));
        assert!(!reg.get("r_mode").unwrap().is_modified());

        // archive_cfg writes latched value and skips TEMP cvars.
        let archived = reg.archive_cfg();
        assert_eq!(archived, "seta cg_fov \"90\"\nseta r_mode \"6\"\n");

        // Setting back to active value clears the latch.
        reg.set_i32("r_mode", 4).unwrap();
        assert_eq!(reg.get("r_mode").unwrap().latched_value(), None);

        // Latch again and apply_latched.
        reg.set_i32("r_mode", 8).unwrap();
        let applied = reg.apply_latched();
        assert_eq!(applied, vec!["r_mode".to_string()]);
        assert_eq!(reg.get_i32("r_mode"), Some(8));
        assert_eq!(reg.get("r_mode").unwrap().latched_value(), None);
        assert!(reg.get("r_mode").unwrap().is_modified());
    }

    #[test]
    fn userinfo_serverinfo_and_tab_completion() {
        let mut reg = CvarRegistry::new();
        reg.register(
            "name",
            "^1Soldier",
            CvarFlags::USERINFO | CvarFlags::ARCHIVE,
        )
        .unwrap();
        reg.register_i32("rate", 25000, CvarFlags::USERINFO)
            .unwrap();
        reg.register("sv_hostname", "ETGold Test", CvarFlags::SERVERINFO)
            .unwrap();
        reg.register("mapname", "oasis", CvarFlags::SERVERINFO)
            .unwrap();
        reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();
        reg.register("cg_drawFPS", "1", CvarFlags::ARCHIVE).unwrap();

        let userinfo = reg.userinfo_string();
        assert_eq!(userinfo.get("name"), Some("^1Soldier"));
        assert_eq!(userinfo.get("rate"), Some("25000"));
        assert_eq!(userinfo.get("sv_hostname"), None);
        assert_eq!(userinfo.to_wire_string(), r"\name\^1Soldier\rate\25000");

        let serverinfo = reg.serverinfo_string();
        assert_eq!(serverinfo.get("mapname"), Some("oasis"));
        assert_eq!(serverinfo.get("sv_hostname"), Some("ETGold Test"));
        assert_eq!(serverinfo.get("name"), None);

        // Info-flagged cvars reject invalid InfoString characters.
        assert!(matches!(
            reg.set("name", "bad;name"),
            Err(CvarError::InvalidInfoValue { .. })
        ));

        // Tab-completion is case-insensitive and alphabetically sorted.
        assert_eq!(reg.complete_prefix("CG_"), vec!["cg_drawFPS", "cg_fov"]);
        assert_eq!(reg.complete_prefix("sv_"), vec!["sv_hostname"]);
        assert!(reg.complete_prefix("nonexistent_").is_empty());
    }

    #[test]
    fn apply_cfg_realistic_etconfig_and_vstr_toggle() {
        let mut reg = CvarRegistry::new();
        reg.register("version", "ET 2.60b", CvarFlags::ROM).unwrap();

        let cfg = r#"
// generated by ET, do not modify
unbindall
bind w "+forward"
bind s "+back"
bind MOUSE1 "+attack"
seta name "^1ETGold^7Player"
seta cg_fov "105" // preferred fov
seta version "ignored_rom"
sets g_gametype "2"
setu rate "25000"

// Classic W:ET vstr toggle script
set gun_on "seta cg_drawGun 1; echo gun_on; set gun_toggle vstr gun_off"
set gun_off "seta cg_drawGun 0; echo gun_off; set gun_toggle vstr gun_on"
set gun_toggle "vstr gun_on"
vstr gun_toggle
vstr gun_toggle

// Self-referential and mutual cycles must not hang or panic
set loop_self "vstr loop_self"
set loop_a "vstr loop_b"
set loop_b "vstr loop_a"
vstr loop_self
vstr loop_a

exec autoexec.cfg
"#;

        let cmds = reg.apply_cfg(cfg);
        assert_eq!(reg.get_str("name"), Some("^1ETGold^7Player"));
        assert_eq!(reg.get_i32("cg_fov"), Some(105));
        assert!(
            reg.get("cg_fov")
                .unwrap()
                .flags()
                .contains(CvarFlags::ARCHIVE)
        );
        assert_eq!(reg.get_str("version"), Some("ET 2.60b"));
        assert_eq!(reg.serverinfo_string().get("g_gametype"), Some("2"));
        assert_eq!(reg.userinfo_string().get("rate"), Some("25000"));
        // Toggle ran twice: on (1) then off (0).
        assert_eq!(reg.get_i32("cg_drawGun"), Some(0));

        assert_eq!(
            cmds,
            vec![
                ConfigCommand::UnbindAll,
                ConfigCommand::Bind {
                    key: "w".into(),
                    command: "+forward".into(),
                },
                ConfigCommand::Bind {
                    key: "s".into(),
                    command: "+back".into(),
                },
                ConfigCommand::Bind {
                    key: "MOUSE1".into(),
                    command: "+attack".into(),
                },
                ConfigCommand::Generic {
                    name: "echo".into(),
                    args: vec!["gun_on".into()],
                },
                ConfigCommand::Generic {
                    name: "echo".into(),
                    args: vec!["gun_off".into()],
                },
                ConfigCommand::Exec {
                    filename: "autoexec.cfg".into(),
                },
            ]
        );

        // Explicit expand_vstr detects cycles and returns VstrRecursionLimit.
        assert!(matches!(
            reg.expand_vstr("loop_self"),
            Err(CvarError::VstrRecursionLimit { .. })
        ));
        assert!(matches!(
            reg.expand_vstr("loop_a"),
            Err(CvarError::VstrRecursionLimit { .. })
        ));
    }

    #[test]
    fn apply_cfg_with_interleaves_commands_in_file_order() {
        let mut reg = CvarRegistry::new();
        reg.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
        reg.set("step", "seta cg_fov 105; echo stepped").unwrap();

        let cfg = "seta cg_fov 100\necho one\nreset cg_fov\nvstr step\nseta cg_fov 120\n";
        let mut seen = Vec::new();
        reg.apply_cfg_with(cfg, |reg, cmd| {
            let fov = reg.get_i32("cg_fov").unwrap();
            if let ConfigCommand::Generic { name, args } = &cmd
                && name == "reset"
            {
                reg.reset(&args[0]).unwrap();
            }
            seen.push((cmd, fov));
        });

        let fovs: Vec<i32> = seen.iter().map(|(_, fov)| *fov).collect();
        // `echo one` sees 100, `reset` sees 100, the vstr's `echo` sees 105.
        assert_eq!(fovs, vec![100, 100, 105]);
        // The final `seta` ran after the reset instead of being clobbered by it.
        assert_eq!(reg.get_i32("cg_fov"), Some(120));
    }

    #[test]
    fn expand_vstr_allows_diamond_reuse_and_enforces_depth() {
        let mut reg = CvarRegistry::new();
        reg.set("leaf", "echo hi").unwrap();
        reg.set("diamond", "vstr leaf; vstr leaf").unwrap();

        let expanded = reg.expand_vstr("diamond").unwrap();
        assert_eq!(expanded.len(), 2);

        reg.set("d0", "vstr d1").unwrap();
        reg.set("d1", "vstr d2").unwrap();
        reg.set("d2", "echo deep").unwrap();

        assert!(reg.expand_vstr_with_max_depth("d0", 3).is_ok());
        assert!(matches!(
            reg.expand_vstr_with_max_depth("d0", 2),
            Err(CvarError::VstrRecursionLimit { max_depth: 2, .. })
        ));
    }

    #[test]
    fn nodefault_and_unsafe_archive_semantics() {
        let mut reg = CvarRegistry::new();
        reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();
        reg.register("con_autoclear", "1", CvarFlags::ARCHIVE_ND)
            .unwrap();
        reg.register("r_mode", "4", CvarFlags::ARCHIVE | CvarFlags::UNSAFE)
            .unwrap();
        reg.register("name", "ETPlayer", CvarFlags::ARCHIVE_ND)
            .unwrap();
        reg.set("name", "etplayer").unwrap(); // case-insensitive default match

        let all = reg.archive_cfg();
        assert!(all.contains("seta cg_fov \"90\"\n"));
        assert!(all.contains("seta r_mode \"4\" unsafe\n"));
        assert!(
            !all.contains("con_autoclear"),
            "NODEFAULT at default is skipped"
        );
        assert!(!all.contains("seta name"));

        reg.set("con_autoclear", "0").unwrap();
        let all = reg.archive_cfg();
        assert!(all.contains("seta con_autoclear \"0\"\n"));

        // `writeconfig -nd` drops every cvar at its default.
        let nd = reg.archive_cfg_with(true);
        assert!(!nd.contains("cg_fov"));
        assert!(nd.contains("seta con_autoclear \"0\"\n"));

        // The `unsafe` marker round-trips through `seta`.
        let mut other = CvarRegistry::new();
        other.apply_cfg(&all);
        assert_eq!(other.get_str("r_mode"), Some("4"));
    }

    #[test]
    fn unset_trim_restart_and_server_flags() {
        let mut reg = CvarRegistry::new();
        reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();
        reg.register("cl_guid", "x", CvarFlags::PROTECTED).unwrap();
        reg.register("fs_game", "etmain", CvarFlags::INIT | CvarFlags::SYSTEMINFO)
            .unwrap();
        reg.register("r_secret", "0", CvarFlags::NOTABCOMPLETE)
            .unwrap();
        reg.set("my_alias", "echo hi").unwrap();
        reg.set("other_alias", "echo yo").unwrap();
        reg.set("cg_fov", "110").unwrap();

        assert_eq!(
            reg.unset("cg_fov").unwrap_err(),
            CvarError::NotUserCreated("cg_fov".into())
        );
        assert!(reg.unset("my_alias").is_ok());
        assert!(!reg.contains("my_alias"));

        assert!(reg.complete_prefix("r_").is_empty(), "NOTABCOMPLETE hidden");

        // Server-side writes: protected and engine cvars are refused, systeminfo is forced.
        assert_eq!(
            reg.set_from_server("cl_guid", "y").unwrap_err(),
            CvarError::Protected("cl_guid".into())
        );
        assert_eq!(
            reg.set_from_server("cg_fov", "50").unwrap_err(),
            CvarError::ServerNotAllowed("cg_fov".into())
        );
        reg.set_from_server("fs_game", "legacy").unwrap();
        assert_eq!(reg.get_str("fs_game"), Some("legacy"));
        let created = reg.set_from_server("sv_newthing", "1").unwrap();
        assert!(
            created
                .flags()
                .contains(CvarFlags::SERVER_CREATED | CvarFlags::ROM)
        );
        // An engine registration clears SERVER_CREATED; servers cannot add it later.
        reg.register("sv_newthing", "1", CvarFlags::empty())
            .unwrap();
        assert!(
            !reg.get("sv_newthing")
                .unwrap()
                .flags()
                .contains(CvarFlags::SERVER_CREATED)
        );
        reg.register("cg_fov", "90", CvarFlags::SERVER_CREATED)
            .unwrap();
        assert!(
            !reg.get("cg_fov")
                .unwrap()
                .flags()
                .contains(CvarFlags::SERVER_CREATED)
        );

        // cvar_restart drops user cvars and resets the rest (INIT stays).
        assert_eq!(reg.restart(), vec!["other_alias".to_owned()]);
        assert_eq!(reg.get_str("cg_fov"), Some("90"));
        assert_eq!(reg.get_str("fs_game"), Some("legacy"));
        reg.set("tmp", "1").unwrap();
        assert_eq!(reg.trim_user_created(), vec!["tmp".to_owned()]);
    }

    #[test]
    fn generation_and_cached_values_stay_in_sync() {
        let mut reg = CvarRegistry::new();
        assert_eq!(reg.generation(), 0);

        reg.register_f32("cg_fov", 90.5, CvarFlags::ARCHIVE)
            .unwrap();
        let g1 = reg.generation();
        assert!(g1 > 0);
        assert_eq!(reg.get_i32("CG_FOV"), Some(90));
        assert!((reg.get_f32("cg_fov").unwrap() - 90.5).abs() < 1e-6);
        assert_eq!(reg.get_bool("cg_fov"), Some(true));

        // Setting the same value does not bump generation.
        reg.set("cg_fov", "90.5").unwrap();
        assert_eq!(reg.generation(), g1);

        // Changing value bumps generation and refreshes cached values.
        reg.set("CG_FOV", "0").unwrap();
        let g2 = reg.generation();
        assert!(g2 > g1);
        assert_eq!(reg.get_i32("cg_fov"), Some(0));
        assert_eq!(reg.get_f32("cg_fov"), Some(0.0));
        assert_eq!(reg.get_bool("cg_fov"), Some(false));

        // Reset bumps generation and restores cached values.
        reg.reset("cg_fov").unwrap();
        let g3 = reg.generation();
        assert!(g3 > g2);
        assert_eq!(reg.get_i32("cg_fov"), Some(90));
        assert_eq!(reg.get_bool("cg_fov"), Some(true));

        // Remove bumps generation.
        assert!(reg.remove("CG_FOV").is_some());
        assert!(reg.generation() > g3);
        assert!(reg.complete_prefix("").is_empty());
    }

    #[test]
    fn setl_creates_then_latches_and_restart_applies_only_matching() {
        let mut reg = CvarRegistry::new();
        // A new cvar takes the first `setl` value directly and becomes LATCH.
        reg.set_latched("s_device", "hw:0").unwrap();
        assert_eq!(reg.get_str("s_device"), Some("hw:0"));
        assert!(
            reg.get("s_device")
                .unwrap()
                .flags()
                .contains(CvarFlags::LATCH)
        );
        // Further edits wait for the restart.
        reg.set_latched("s_device", "hw:1").unwrap();
        assert_eq!(reg.get_str("s_device"), Some("hw:0"));
        assert_eq!(reg.get("s_device").unwrap().latched_value(), Some("hw:1"));

        reg.register("net_enabled", "1", CvarFlags::LATCH | CvarFlags::ARCHIVE)
            .unwrap();
        reg.set("net_enabled", "3").unwrap();
        assert_eq!(reg.get_i32("net_enabled"), Some(1));

        // `net_restart` only applies the network cvars.
        let applied =
            reg.apply_latched_matching(|n| n.len() > 4 && n[..4].eq_ignore_ascii_case("net_"));
        assert_eq!(applied, vec!["net_enabled".to_owned()]);
        assert_eq!(reg.get_i32("net_enabled"), Some(3));
        assert_eq!(reg.get_str("s_device"), Some("hw:0"));
        assert_eq!(reg.apply_latched(), vec!["s_device".to_owned()]);
        assert_eq!(reg.get_str("s_device"), Some("hw:1"));

        // `.cfg` `setl` lines go through the same path.
        let rest = reg.apply_cfg("setl r_picmip 1\nsetl r_picmip 2\n");
        assert!(rest.is_empty());
        assert_eq!(reg.get_i32("r_picmip"), Some(1));
        assert_eq!(reg.get("r_picmip").unwrap().latched_value(), Some("2"));
    }

    #[test]
    fn add_flags_merges_without_changing_value() {
        let mut reg = CvarRegistry::new();
        reg.register("r_fullscreen", "0", CvarFlags::ARCHIVE)
            .unwrap();
        reg.set("r_fullscreen", "1").unwrap();
        let generation = reg.generation();
        assert!(reg.add_flags("r_fullscreen", CvarFlags::UNSAFE));
        let cvar = reg.get("r_fullscreen").unwrap();
        assert_eq!(cvar.value(), "1");
        assert!(
            cvar.flags()
                .contains(CvarFlags::ARCHIVE | CvarFlags::UNSAFE)
        );
        assert_eq!(reg.generation(), generation);
        assert!(!reg.add_flags("missing", CvarFlags::UNSAFE));
    }

    #[test]
    fn set_safe_blocks_protected_rom_and_init_cvars() {
        let mut reg = CvarRegistry::new();
        reg.register("cl_guid", "abc", CvarFlags::PROTECTED)
            .unwrap();
        reg.register(
            "auth_server",
            "https://example.invalid",
            CvarFlags::PROTECTED | CvarFlags::SYSTEMINFO,
        )
        .unwrap();
        reg.register("version", "ET 2.60b", CvarFlags::ROM).unwrap();
        reg.register("net_qport", "1234", CvarFlags::INIT).unwrap();
        reg.register("fs_game", "etmain", CvarFlags::INIT | CvarFlags::SYSTEMINFO)
            .unwrap();
        reg.register(
            "sv_serverid",
            "1",
            CvarFlags::SERVER_CREATED | CvarFlags::ROM,
        )
        .unwrap();
        reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();

        assert_eq!(
            reg.set_safe("cl_guid", "spoofed").unwrap_err(),
            CvarError::Protected("cl_guid".into())
        );
        assert_eq!(
            reg.set_safe("auth_server", "https://evil.invalid")
                .unwrap_err(),
            CvarError::Protected("auth_server".into())
        );
        assert_eq!(
            reg.set_safe("version", "spoofed").unwrap_err(),
            CvarError::ReadOnly("version".into())
        );
        assert_eq!(
            reg.set_safe("net_qport", "9999").unwrap_err(),
            CvarError::WriteProtected("net_qport".into())
        );
        assert_eq!(reg.get_str("version"), Some("ET 2.60b"));
        assert_eq!(reg.get_str("net_qport"), Some("1234"));

        // Server-managed SYSTEMINFO / SERVER_CREATED cvars remain writable for CS_SYSTEMINFO.
        reg.set_safe("fs_game", "legacy").unwrap();
        assert_eq!(reg.get_str("fs_game"), Some("legacy"));
        reg.set_safe("sv_serverid", "2").unwrap();
        assert_eq!(reg.get_str("sv_serverid"), Some("2"));

        // Regular and unknown cvars remain writable.
        reg.set_safe("cg_fov", "100").unwrap();
        assert_eq!(reg.get_str("cg_fov"), Some("100"));
        reg.set_safe("custom_var", "42").unwrap();
        assert_eq!(reg.get_str("custom_var"), Some("42"));
    }

    #[test]
    fn archive_generation_tracks_only_archived_cvars() {
        let mut reg = CvarRegistry::new();
        assert_eq!(reg.archive_generation(), 0);

        // Non-archived cvar registration & mutation leave archive_generation untouched.
        reg.register("cl_demooffset", "0", CvarFlags::ROM).unwrap();
        reg.register("cg_uinfo", "0 0 125", CvarFlags::USERINFO)
            .unwrap();
        assert_eq!(reg.archive_generation(), 0);
        reg.force_set("cl_demooffset", "65536").unwrap();
        reg.force_set("cg_uinfo", "13 0 100").unwrap();
        reg.set("temp_user", "1").unwrap();
        assert_eq!(reg.archive_generation(), 0);
        assert!(reg.generation() > 0);

        // Registering and modifying ARCHIVE cvars increments archive_generation.
        reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();
        let a1 = reg.archive_generation();
        assert!(a1 > 0);
        // Setting identical value does not bump archive_generation.
        reg.set("cg_fov", "90").unwrap();
        assert_eq!(reg.archive_generation(), a1);
        reg.set("cg_fov", "105").unwrap();
        let a2 = reg.archive_generation();
        assert!(a2 > a1);

        // Latching an ARCHIVE | LATCH cvar bumps archive_generation since archive_cfg writes it.
        reg.register("r_mode", "4", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        let a3 = reg.archive_generation();
        assert!(a3 > a2);
        reg.set("r_mode", "6").unwrap();
        let a4 = reg.archive_generation();
        assert!(a4 > a3);
        // Re-latching the same value does not bump archive_generation.
        reg.set("r_mode", "6").unwrap();
        assert_eq!(reg.archive_generation(), a4);

        // Resetting/removing ARCHIVE cvars bumps archive_generation; non-archived remove doesn't.
        reg.reset("cg_fov").unwrap();
        let a5 = reg.archive_generation();
        assert!(a5 > a4);
        assert!(reg.remove("temp_user").is_some());
        assert_eq!(reg.archive_generation(), a5);
        assert!(reg.remove("cg_fov").is_some());
        assert!(reg.archive_generation() > a5);
    }
}
