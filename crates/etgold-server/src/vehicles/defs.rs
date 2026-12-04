use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use etgold_net::{
    CS_VEHICLE_DEFS_BASE, CS_VEHICLE_DEFS_END, VehicleDefWireEntry,
    decode_vehicle_def_configstrings, encode_vehicle_def_configstrings,
};
use etgold_physics::vehicle::definition::{STOCK_TEAM_VEHICLE_DEFS, stock_team_vehicle_def_toml};
use etgold_physics::{
    DynamicVehicleSpec, MAX_VEHICLE_DEF_BYTES, VehicleDefId, VehicleDefRegistry, VehicleDefinition,
    VehicleType, canonical_vehicle_def_hash,
};
use etgold_vfs::Vfs;

use super::spawns::referenced_pad_def_ids;
use crate::game_abi::GameEngineBridge;

/// Loaded map vehicle definitions (`vehicles/*.vehicle.toml`) pairing a [`VehicleDefRegistry`]
/// with shared [`DynamicVehicleSpec`] handles and source VFS paths.
#[derive(Debug, Clone)]
pub struct LoadedVehicleDefs {
    /// Registry containing built-ins (`tank = 0`, `transport_truck = 1`) plus valid custom defs.
    pub registry: VehicleDefRegistry,
    specs: HashMap<VehicleDefId, Arc<DynamicVehicleSpec>>,
    vfs_paths: HashMap<VehicleDefId, String>,
    /// Embedded stock team definitions ([`STOCK_TEAM_VEHICLE_DEFS`], #172) registered without a
    /// map file: published only while a `vehicle_spawn` pad uses them.
    stock_ids: BTreeSet<VehicleDefId>,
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
            stock_ids: BTreeSet::new(),
        }
    }

    /// Register the embedded stock per-team definitions ([`STOCK_TEAM_VEHICLE_DEFS`]: Allied /
    /// Axis tank and truck, #172) after the map's own definitions, skipping any name the map
    /// already provides (a map file of the same name overrides the stock one).
    pub fn register_stock_team_defs(&mut self) {
        for (name, toml) in STOCK_TEAM_VEHICLE_DEFS {
            if self.registry.id_by_name(name).is_some() {
                continue;
            }
            let path = format!("vehicles/{name}.vehicle.toml");
            if let Some(id) = self.try_register_toml(&path, toml) {
                self.stock_ids.insert(id);
            }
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
        loaded.register_stock_team_defs();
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
                        let stock_text = stock_team_vehicle_def_toml(&entry.vfs_path);
                        let Some(text) = read_bridge_vfs_text(engine, &entry.vfs_path)
                            .or_else(|| stock_text.map(str::to_owned))
                        else {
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
                        if stock_text == Some(text.as_str()) {
                            loaded.stock_ids.insert(def_id);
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
            loaded.register_stock_team_defs();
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
        loaded.register_stock_team_defs();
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
    /// map-provided custom definitions plus any built-in or stock team definitions a
    /// `vehicle_spawn` entity in `entity_string` can spawn).
    #[must_use]
    pub fn build_wire_entries(&self, entity_string: &str) -> Vec<VehicleDefWireEntry> {
        let mut active_ids = BTreeSet::new();
        for (id, _, _) in self.registry.iter() {
            if id.0 >= VehicleDefId::FIRST_CUSTOM_ID && !self.stock_ids.contains(&id) {
                active_ids.insert(id);
            }
        }
        for id in referenced_pad_def_ids(entity_string, &self.registry) {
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

#[cfg(test)]
mod tests {
    use etgold_physics::format_vehicle_def_hash;

    use super::*;

    #[test]
    fn stock_team_defs_are_published_only_when_a_pad_uses_them() {
        let mut loaded = LoadedVehicleDefs::with_builtins();
        loaded.register_stock_team_defs();
        // Idempotent: names already registered are skipped.
        loaded.register_stock_team_defs();
        for (name, _) in STOCK_TEAM_VEHICLE_DEFS {
            let id = loaded.registry.id_by_name(name).expect("stock team def");
            assert!(loaded.spec_arc(id).is_some());
        }
        assert_eq!(loaded.registry.len(), 2 + STOCK_TEAM_VEHICLE_DEFS.len());

        let classic = r#"{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" }"#;
        let entries = loaded.build_wire_entries(classic);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, VehicleDefId::TANK.0);

        let roles = r#"
{ "classname" "vehicle_spawn" "vehicle_role" "tank" "team" "axis" }
{ "classname" "vehicle_spawn" "vehicle_role" "tank" "team" "allies" }
"#;
        let entries = loaded.build_wire_entries(roles);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["allied_tank", "axis_tank"]);
        let axis = &entries[1];
        assert_eq!(axis.vfs_path, "vehicles/axis_tank.vehicle.toml");
        assert_eq!(
            Some(axis.content_hash.as_str()),
            stock_team_vehicle_def_toml(&axis.vfs_path)
                .map(format_vehicle_def_hash)
                .as_deref()
        );
    }

    #[test]
    fn map_file_overrides_a_stock_team_def_of_the_same_name() {
        let map_toml = etgold_physics::vehicle::definition::STOCK_AXIS_TANK_VEHICLE_TOML.replacen(
            "display_name = \"Jagdpanther\"",
            "display_name = \"Map Tank\"",
            1,
        );
        let mut loaded = LoadedVehicleDefs::with_builtins();
        let map_id = loaded
            .try_register_toml("vehicles/axis_tank.vehicle.toml", &map_toml)
            .expect("map axis_tank");
        loaded.register_stock_team_defs();
        assert_eq!(loaded.registry.id_by_name("axis_tank"), Some(map_id));
        assert_eq!(
            loaded.registry.get(map_id).map(|d| d.display_name.as_str()),
            Some("Map Tank")
        );
        // Map-provided definitions are always published, like any custom vehicle.
        let entries = loaded.build_wire_entries("");
        assert!(entries.iter().any(|e| e.id == map_id.0));
        assert!(!entries.iter().any(|e| e.name == "allied_tank"));
    }
}
