//! Typed cvar registry with idTech3 flag enforcement, latching, cheats, and `.cfg` execution.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Bound;

use crate::error::CvarError;
use crate::flags::CvarFlags;
use crate::info_string::InfoString;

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

#[derive(Debug, Clone)]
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
/// optional pending `latched_value`, idTech3 [`CvarFlags`], and a modification count.
#[derive(Debug, Clone)]
pub struct Cvar {
    name: String,
    value: String,
    reset_value: String,
    latched_value: Option<String>,
    flags: CvarFlags,
    modification_count: u64,
    cached_i32: i32,
    cached_f32: f32,
    cached_bool: bool,
}

impl PartialEq for Cvar {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.value == other.value
            && self.reset_value == other.reset_value
            && self.latched_value == other.latched_value
            && self.flags == other.flags
            && self.modification_count == other.modification_count
    }
}

impl Eq for Cvar {}

impl Cvar {
    fn new_inner(name: &str, value: &str, flags: CvarFlags, modification_count: u64) -> Self {
        let (cached_i32, cached_f32, cached_bool) = parse_cached_values(value);
        Self {
            name: name.to_owned(),
            value: value.to_owned(),
            reset_value: value.to_owned(),
            latched_value: None,
            flags,
            modification_count,
            cached_i32,
            cached_f32,
            cached_bool,
        }
    }

    /// Changes the active value and bumps the modification count.
    fn assign(&mut self, value: &str) {
        let (cached_i32, cached_f32, cached_bool) = parse_cached_values(value);
        value.clone_into(&mut self.value);
        self.cached_i32 = cached_i32;
        self.cached_f32 = cached_f32;
        self.cached_bool = cached_bool;
        self.modification_count += 1;
    }

    /// Assigns `reset_value`, returning `true` when the active value changed.
    fn assign_reset(&mut self) -> bool {
        if self.value == self.reset_value {
            return false;
        }
        let reset = std::mem::take(&mut self.reset_value);
        self.assign(&reset);
        self.reset_value = reset;
        true
    }

    /// Applies a pending latched value, returning `true` when the active value changed.
    fn apply_pending_latch(&mut self) -> bool {
        match self.latched_value.take() {
            Some(latched) if latched != self.value => {
                self.assign(&latched);
                true
            }
            _ => false,
        }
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
#[derive(Debug, Clone, Default)]
pub struct CvarRegistry {
    cvars: BTreeMap<AsciiCiString, Cvar>,
    cheats_enabled: bool,
    generation: u64,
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
                    let value_changed = cvar.assign_reset();
                    changed |= value_changed;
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
    /// If the cvar already exists (for example, pre-created via `set`),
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
            let was_user_created = cvar.flags.contains(CvarFlags::USER_CREATED);
            if was_user_created && !flags.contains(CvarFlags::USER_CREATED) {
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
            // Match id Tech 3 / ET:Legacy `Cvar_Get`: only force-reset a `ROM` cvar to the
            // registered default when reclaiming a `USER_CREATED` variable. When the engine
            // already registered a `ROM` cvar and populated its runtime value via `force_set`
            // (e.g. `mapname = "oasis"`, `sv_cheats = "1"`), a game module re-registering it
            // with `trap_Cvar_Register(..., "", CVAR_ROM)` must preserve the live value.
            let rom_reclaim = was_user_created && cvar.flags.contains(CvarFlags::ROM);
            let reset_changed = if !prev_flags.contains(CvarFlags::ROM) || was_user_created {
                let changed = cvar.reset_value != default_value;
                default_value.clone_into(&mut cvar.reset_value);
                changed
            } else {
                false
            };

            let mut changed = cvar.apply_pending_latch();

            let must_reset = rom_reclaim
                || (cvar.flags.contains(CvarFlags::CHEAT) && !cheats_enabled)
                || (cvar.flags.intersects(CvarFlags::INFO_MASK)
                    && !InfoString::is_valid_value(&cvar.value));

            if must_reset {
                cvar.latched_value = None;
                changed |= cvar.assign_reset();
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
            let cvar = self
                .cvars
                .entry(key)
                .or_insert_with(|| Cvar::new_inner(name, default_value, flags, 0));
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
            if cvar.apply_pending_latch() {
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
                cvar.assign(value);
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
            let cvar = self
                .cvars
                .entry(key)
                .or_insert_with(|| Cvar::new_inner(name, value, flags, 1));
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
        let value_changed = cvar.assign_reset();
        if value_changed {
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
            let value_changed = cvar.assign_reset();
            changed |= value_changed;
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
        self.apply_latched_matching(|_| true)
    }

    /// Applies the pending latched value for a single named cvar, returning `true` if
    /// its active value changed.
    pub fn apply_latched_cvar(&mut self, name: &str) -> bool {
        let generation = &mut self.generation;
        let archive_generation = &mut self.archive_generation;
        let Some(cvar) = self.cvars.get_mut(AsciiCiStr::new(name)) else {
            return false;
        };
        if cvar.apply_pending_latch() {
            *generation = generation.wrapping_add(1);
            if cvar.flags.contains(CvarFlags::ARCHIVE) {
                *archive_generation = archive_generation.wrapping_add(1);
            }
            return true;
        }
        false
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

    /// Builds the client `userinfo` [`InfoString`] from all `CvarFlags::USERINFO` cvars.
    #[must_use]
    pub fn userinfo_string(&self) -> InfoString {
        let mut info = InfoString::new();
        for cvar in self.cvars.values() {
            if cvar.flags.contains(CvarFlags::USERINFO)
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
mod tests;
