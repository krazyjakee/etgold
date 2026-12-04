use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use etgold_net::{
    CS_VEHICLE_DEFS_BASE, CS_VEHICLE_DEFS_END, VehicleDefWireEntry,
    decode_vehicle_def_configstrings, encode_vehicle_def_configstrings,
};
use etgold_physics::{
    DynamicVehicleSpec, MAX_VEHICLE_DEF_BYTES, VehicleDefId, VehicleDefRegistry, VehicleDefinition,
    VehicleType, canonical_vehicle_def_hash,
};
use etgold_vfs::Vfs;

use super::spawns::parse_entity_blocks;
use crate::game_abi::GameEngineBridge;

/// Loaded map vehicle definitions (`vehicles/*.vehicle.toml`) pairing a [`VehicleDefRegistry`]
/// with shared [`DynamicVehicleSpec`] handles and source VFS paths.
#[derive(Debug, Clone)]
pub struct LoadedVehicleDefs {
    /// Registry containing built-ins (`tank = 0`, `transport_truck = 1`) plus valid custom defs.
    pub registry: VehicleDefRegistry,
    specs: HashMap<VehicleDefId, Arc<DynamicVehicleSpec>>,
    vfs_paths: HashMap<VehicleDefId, String>,
}

impl Default for LoadedVehicleDefs {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl LoadedVehicleDefs {
    /// Construct a definition set pre-populated with built-in `tank` (`0`) and
    /// `transport_truck` (`1`).
    #[must_use]
    pub fn with_builtins() -> Self {
        let registry = VehicleDefRegistry::with_builtins();
        let mut specs = HashMap::new();
        let mut vfs_paths = HashMap::new();
        for (id, def, spec) in registry.iter() {
            specs.insert(id, Arc::new(spec.clone()));
            vfs_paths.insert(id, format!("vehicles/{}.vehicle.toml", def.name));
        }
        Self {
            registry,
            specs,
            vfs_paths,
        }
    }

    /// Discover and load all `vehicles/*.vehicle.toml` files from `vfs` on top of built-ins,
    /// validating bounds and skipping malformed or duplicate files with warnings without panicking.
    ///
    /// Reading `.vehicle.toml` files via [`Vfs::read_bytes`] automatically marks any `.pk3` that
    /// supplied a definition as referenced for `sv_pure`.
    #[must_use]
    pub fn load_from_vfs(vfs: &Vfs) -> Self {
        let mut loaded = Self::with_builtins();
        let paths = vfs
            .list_files("vehicles", Some(".vehicle.toml"))
            .unwrap_or_default();
        for path in paths {
            let bytes = match vfs.read_bytes(&path) {
                Ok(b) => b,
                Err(err) => {
                    tracing::warn!(
                        path = %path,
                        error = %err,
                        "failed to read vehicle definition from VFS; skipping"
                    );
                    continue;
                }
            };
            if bytes.len() > MAX_VEHICLE_DEF_BYTES {
                tracing::warn!(
                    path = %path,
                    bytes = bytes.len(),
                    max = MAX_VEHICLE_DEF_BYTES,
                    "skipping oversized vehicle definition"
                );
                continue;
            }
            let text = match std::str::from_utf8(&bytes) {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!(
                        path = %path,
                        error = %err,
                        "skipping non-UTF-8 vehicle definition"
                    );
                    continue;
                }
            };
            let _ = loaded.try_register_toml(&path, text);
        }
        loaded
    }

    /// Load definitions either from server-published `CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END`
    /// configstrings (preserving exact server-assigned IDs) or directly from VFS via `engine`.
    ///
    /// Returns `(loaded, came_from_configstrings)`.
    pub(crate) fn load_from_bridge(engine: &mut dyn GameEngineBridge) -> (Self, bool) {
        let mut raw_slots: Vec<(u16, String)> = Vec::new();
        for idx in CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END {
            let val = engine.get_configstring(idx);
            if !val.is_empty() {
                raw_slots.push((idx, val));
            }
        }
        if !raw_slots.is_empty() {
            let mut loaded = Self::with_builtins();
            let slot_refs: Vec<(u16, &str)> =
                raw_slots.iter().map(|(i, s)| (*i, s.as_str())).collect();
            match decode_vehicle_def_configstrings(slot_refs) {
                Ok(entries) => {
                    for entry in entries {
                        if entry.id < VehicleDefId::FIRST_CUSTOM_ID {
                            continue;
                        }
                        let Some(text) = read_bridge_vfs_text(engine, &entry.vfs_path) else {
                            tracing::warn!(
                                id = entry.id,
                                name = %entry.name,
                                path = %entry.vfs_path,
                                "failed to read vehicle definition referenced by configstring"
                            );
                            continue;
                        };
                        let def = match VehicleDefinition::parse_toml(&text) {
                            Ok(d) => d,
                            Err(err) => {
                                tracing::warn!(
                                    id = entry.id,
                                    path = %entry.vfs_path,
                                    error = %err,
                                    "skipping invalid vehicle definition referenced by configstring"
                                );
                                continue;
                            }
                        };
                        let hash = canonical_vehicle_def_hash(&text);
                        let hash_hex = format!("{hash:016x}");
                        if hash_hex != entry.content_hash {
                            tracing::warn!(
                                id = entry.id,
                                path = %entry.vfs_path,
                                expected = %entry.content_hash,
                                actual = %hash_hex,
                                "vehicle definition hash mismatch against configstring"
                            );
                        }
                        let def_id = VehicleDefId(entry.id);
                        if let Err(err) = loaded.registry.register_with_id(def_id, def, hash) {
                            tracing::warn!(
                                id = entry.id,
                                path = %entry.vfs_path,
                                error = %err,
                                "failed to register vehicle definition from configstring"
                            );
                            continue;
                        }
                        if let Some(spec) = loaded.registry.get_spec(def_id) {
                            loaded.specs.insert(def_id, Arc::new(spec.clone()));
                        }
                        loaded.vfs_paths.insert(def_id, entry.vfs_path);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "malformed CS_VEHICLE_DEFS configstrings; falling back to built-ins"
                    );
                }
            }
            return (loaded, true);
        }

        let mut loaded = Self::with_builtins();
        let mut files = engine.fs_get_file_list("vehicles", ".vehicle.toml");
        files.sort();
        files.dedup();
        for file in files {
            let path = if file.starts_with("vehicles/") {
                file
            } else {
                format!("vehicles/{file}")
            };
            let Some(text) = read_bridge_vfs_text(engine, &path) else {
                continue;
            };
            let _ = loaded.try_register_toml(&path, &text);
        }
        (loaded, false)
    }

    /// Parse, validate, and register one `.vehicle.toml` payload, logging a warning and returning
    /// `None` on invalid syntax, out-of-range fields, or duplicate names.
    pub fn try_register_toml(&mut self, vfs_path: &str, toml_str: &str) -> Option<VehicleDefId> {
        let def = match VehicleDefinition::parse_toml(toml_str) {
            Ok(d) => d,
            Err(err) => {
                tracing::warn!(
                    path = %vfs_path,
                    error = %err,
                    "skipping malformed or invalid vehicle definition"
                );
                return None;
            }
        };
        let hash = canonical_vehicle_def_hash(toml_str);
        if let Some((existing_id, existing_def)) = self.registry.get_by_name(&def.name)
            && existing_def.name == def.name
        {
            if existing_id.0 < VehicleDefId::FIRST_CUSTOM_ID {
                if self.registry.content_hash(existing_id) == Some(hash) {
                    tracing::debug!(
                        path = %vfs_path,
                        name = %def.name,
                        "VFS vehicle definition matches built-in definition"
                    );
                } else {
                    tracing::warn!(
                        path = %vfs_path,
                        name = %def.name,
                        "ignoring VFS override for built-in vehicle definition"
                    );
                }
            } else {
                tracing::warn!(
                    path = %vfs_path,
                    name = %def.name,
                    "skipping duplicate custom vehicle definition"
                );
            }
            return None;
        }
        match self.registry.register_from_toml(toml_str) {
            Ok(id) => {
                if let Some(spec) = self.registry.get_spec(id) {
                    self.specs.insert(id, Arc::new(spec.clone()));
                }
                self.vfs_paths.insert(id, vfs_path.to_owned());
                Some(id)
            }
            Err(err) => {
                tracing::warn!(
                    path = %vfs_path,
                    error = %err,
                    "failed to register vehicle definition"
                );
                None
            }
        }
    }

    /// Return the shared runtime [`DynamicVehicleSpec`] for `id`, if registered.
    #[must_use]
    pub fn spec_arc(&self, id: VehicleDefId) -> Option<Arc<DynamicVehicleSpec>> {
        self.specs.get(&id).map(Arc::clone)
    }

    /// Build sorted wire directory entries for all active map vehicle definitions (all loaded
    /// custom definitions plus any built-ins referenced by `vehicle_spawn` entities in
    /// `entity_string`).
    #[must_use]
    pub fn build_wire_entries(&self, entity_string: &str) -> Vec<VehicleDefWireEntry> {
        let mut active_ids = BTreeSet::new();
        for (id, _, _) in self.registry.iter() {
            if id.0 >= VehicleDefId::FIRST_CUSTOM_ID {
                active_ids.insert(id);
            }
        }
        for id in referenced_vehicle_def_ids(entity_string, &self.registry) {
            active_ids.insert(id);
        }
        let mut entries = Vec::with_capacity(active_ids.len());
        for id in active_ids {
            let Some(def) = self.registry.get(id) else {
                continue;
            };
            let Some(hash) = self.registry.content_hash(id) else {
                continue;
            };
            let vfs_path = self
                .vfs_paths
                .get(&id)
                .cloned()
                .unwrap_or_else(|| format!("vehicles/{}.vehicle.toml", def.name));
            entries.push(VehicleDefWireEntry {
                id: id.0,
                name: def.name.clone(),
                vfs_path,
                content_hash: format!("{hash:016x}"),
            });
        }
        entries
    }

    /// Encode active map vehicle definitions into `CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END`,
    /// clearing any unused slots first.
    pub fn publish_configstrings(&self, entity_string: &str, mut set_cs: impl FnMut(u16, &str)) {
        for idx in CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END {
            set_cs(idx, "");
        }
        let entries = self.build_wire_entries(entity_string);
        if entries.is_empty() {
            return;
        }
        match encode_vehicle_def_configstrings(&entries) {
            Ok(chunks) => {
                for (idx, payload) in chunks {
                    set_cs(idx, &payload);
                }
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    count = entries.len(),
                    "failed to encode vehicle definition configstrings"
                );
            }
        }
    }
}

fn read_bridge_vfs_text(engine: &mut dyn GameEngineBridge, path: &str) -> Option<String> {
    let (handle, len) = engine.fs_open_read(path)?;
    if len < 0 || (len as usize) > MAX_VEHICLE_DEF_BYTES {
        engine.fs_close(handle);
        tracing::warn!(
            path = %path,
            bytes = len,
            max = MAX_VEHICLE_DEF_BYTES,
            "skipping oversized or unreadable vehicle definition"
        );
        return None;
    }
    let bytes = engine.fs_read(handle, len as usize);
    engine.fs_close(handle);
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(err) => {
            tracing::warn!(
                path = %path,
                error = %err,
                "skipping non-UTF-8 vehicle definition"
            );
            None
        }
    }
}

pub(in crate::vehicles) fn legacy_vehicle_type_for_spec(spec: &DynamicVehicleSpec) -> VehicleType {
    spec.legacy_vehicle_type
        .unwrap_or(if spec.class.is_tracked() {
            VehicleType::Tank
        } else {
            VehicleType::TransportTruck
        })
}

/// Quietly collect all registered [`VehicleDefId`]s referenced by `vehicle_spawn` entities in
/// `entity_string` (used for configstring publication without duplicating unknown-type warnings).
fn referenced_vehicle_def_ids(
    entity_string: &str,
    registry: &VehicleDefRegistry,
) -> Vec<VehicleDefId> {
    let mut out = Vec::new();
    for props in parse_entity_blocks(entity_string) {
        let Some(classname) = props.get("classname") else {
            continue;
        };
        if !classname.eq_ignore_ascii_case("vehicle_spawn") {
            continue;
        }
        let raw_name = props
            .get("vehicle_type")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("tank");
        if let Some(id) = registry.id_by_name(raw_name) {
            out.push(id);
        }
    }
    out
}
