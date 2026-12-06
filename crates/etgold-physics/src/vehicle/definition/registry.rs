//! Runtime vehicle definition registry, name normalization, and canonical TOML hashing.

use std::collections::BTreeMap;

use super::schema::VehicleDefinition;
use super::spec::{DynamicVehicleSpec, to_vehicle_spec};
use super::{
    BUILTIN_TANK_VEHICLE_TOML, BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML, MAX_VEHICLE_DEFS,
    VehicleDefError, VehicleDefId, VehicleFaction,
};

/// Normalize a vehicle name (trimmed ASCII lowercase).
#[must_use]
pub fn normalize_vehicle_name(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Deterministic 64-bit FNV-1a content hash over normalized LF line endings for `sv_pure` parity.
#[must_use]
pub fn canonical_vehicle_def_hash(toml_str: &str) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = FNV_OFFSET_BASIS;
    let bytes = toml_str.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 1;
            continue;
        }
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    hash
}

/// Format [`canonical_vehicle_def_hash`] as 16 lowercase hex digits.
#[must_use]
pub fn format_vehicle_def_hash(toml_str: &str) -> String {
    format!("{:016x}", canonical_vehicle_def_hash(toml_str))
}

#[derive(Debug, Clone)]
struct RegistryEntry {
    id: VehicleDefId,
    def: VehicleDefinition,
    spec: DynamicVehicleSpec,
    content_hash: u64,
}

/// Runtime registry mapping vehicle names and stable [`VehicleDefId`]s to validated
/// [`VehicleDefinition`] + [`DynamicVehicleSpec`] records.
///
/// Built-in IDs are always pinned:
/// - `VehicleDefId(0)` -> `"tank"`
/// - `VehicleDefId(1)` -> `"transport_truck"`
#[derive(Debug, Clone)]
pub struct VehicleDefRegistry {
    entries: BTreeMap<VehicleDefId, RegistryEntry>,
    by_name: BTreeMap<String, VehicleDefId>,
    next_id: u16,
}

impl Default for VehicleDefRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl VehicleDefRegistry {
    /// Construct a registry pre-populated with built-in `tank` (`0`) and `transport_truck` (`1`).
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut reg = Self {
            entries: BTreeMap::new(),
            by_name: BTreeMap::new(),
            next_id: 0,
        };
        let tank_id = reg
            .register_from_toml(BUILTIN_TANK_VEHICLE_TOML)
            .expect("built-in tank.vehicle.toml must be valid");
        debug_assert_eq!(tank_id, VehicleDefId::TANK);
        let truck_id = reg
            .register_from_toml(BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML)
            .expect("built-in transport_truck.vehicle.toml must be valid");
        debug_assert_eq!(truck_id, VehicleDefId::TRANSPORT_TRUCK);
        reg
    }

    /// Parse, validate, and register a `.vehicle.toml` definition, returning its assigned
    /// [`VehicleDefId`].
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] on invalid TOML, duplicate name, or capacity overflow.
    pub fn register_from_toml(&mut self, toml_str: &str) -> Result<VehicleDefId, VehicleDefError> {
        let def = VehicleDefinition::parse_toml(toml_str)?;
        let hash = canonical_vehicle_def_hash(toml_str);
        self.register_with_hash(def, hash)
    }

    /// Register a pre-validated [`VehicleDefinition`], assigning the next sequential
    /// [`VehicleDefId`].
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] if validation fails, the name already exists, or the registry
    /// is full.
    pub fn register(
        &mut self,
        mut def: VehicleDefinition,
    ) -> Result<VehicleDefId, VehicleDefError> {
        def.name = normalize_vehicle_name(&def.name);
        def.display_name = def.display_name.trim().to_owned();
        def.validate()?;
        let hash = canonical_vehicle_def_hash(&def.name);
        self.register_with_hash(def, hash)
    }

    /// Register a definition at an explicit server-assigned [`VehicleDefId`] (used by clients
    /// synchronizing definitions from network configstrings).
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] if validation fails, `id` is out of range, or `id`/`name`
    /// collides with an existing entry.
    pub fn register_with_id(
        &mut self,
        id: VehicleDefId,
        mut def: VehicleDefinition,
        content_hash: u64,
    ) -> Result<(), VehicleDefError> {
        if usize::from(id.0) >= MAX_VEHICLE_DEFS {
            return Err(VehicleDefError::CapacityExceeded {
                max: MAX_VEHICLE_DEFS,
            });
        }
        def.name = normalize_vehicle_name(&def.name);
        def.display_name = def.display_name.trim().to_owned();
        def.validate()?;
        if self.entries.contains_key(&id) {
            return Err(VehicleDefError::DuplicateId(id));
        }
        if self.by_name.contains_key(&def.name) {
            return Err(VehicleDefError::DuplicateName(def.name));
        }
        if self.entries.len() >= MAX_VEHICLE_DEFS {
            return Err(VehicleDefError::CapacityExceeded {
                max: MAX_VEHICLE_DEFS,
            });
        }
        let spec = to_vehicle_spec(&def);
        let name = def.name.clone();
        self.entries.insert(
            id,
            RegistryEntry {
                id,
                def,
                spec,
                content_hash,
            },
        );
        self.by_name.insert(name, id);
        if id.0 >= self.next_id {
            self.next_id = id.0.saturating_add(1);
        }
        Ok(())
    }

    fn register_with_hash(
        &mut self,
        def: VehicleDefinition,
        content_hash: u64,
    ) -> Result<VehicleDefId, VehicleDefError> {
        if self.by_name.contains_key(&def.name) {
            return Err(VehicleDefError::DuplicateName(def.name));
        }
        while self.entries.contains_key(&VehicleDefId(self.next_id))
            && usize::from(self.next_id) < MAX_VEHICLE_DEFS
        {
            self.next_id = self.next_id.saturating_add(1);
        }
        if usize::from(self.next_id) >= MAX_VEHICLE_DEFS || self.entries.len() >= MAX_VEHICLE_DEFS {
            return Err(VehicleDefError::CapacityExceeded {
                max: MAX_VEHICLE_DEFS,
            });
        }
        let id = VehicleDefId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let spec = to_vehicle_spec(&def);
        let name = def.name.clone();
        self.entries.insert(
            id,
            RegistryEntry {
                id,
                def,
                spec,
                content_hash,
            },
        );
        self.by_name.insert(name, id);
        Ok(id)
    }

    /// Number of registered vehicle definitions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no definitions are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up a [`VehicleDefinition`] by its [`VehicleDefId`].
    #[must_use]
    pub fn get(&self, id: VehicleDefId) -> Option<&VehicleDefinition> {
        self.entries.get(&id).map(|e| &e.def)
    }

    /// Look up the precomputed [`DynamicVehicleSpec`] by [`VehicleDefId`].
    #[must_use]
    pub fn get_spec(&self, id: VehicleDefId) -> Option<&DynamicVehicleSpec> {
        self.entries.get(&id).map(|e| &e.spec)
    }

    /// Look up the canonical 64-bit content hash for `id`.
    #[must_use]
    pub fn content_hash(&self, id: VehicleDefId) -> Option<u64> {
        self.entries.get(&id).map(|e| e.content_hash)
    }

    /// Resolve a vehicle name (case-insensitive; supports legacy `"truck"` alias for
    /// `"transport_truck"` unless a custom `"truck"` definition was registered).
    #[must_use]
    pub fn id_by_name(&self, raw_name: &str) -> Option<VehicleDefId> {
        let key = normalize_vehicle_name(raw_name);
        if let Some(&id) = self.by_name.get(&key) {
            return Some(id);
        }
        if key == "truck" {
            return self.by_name.get("transport_truck").copied();
        }
        None
    }

    /// Look up `(VehicleDefId, &VehicleDefinition)` by normalized name.
    #[must_use]
    pub fn get_by_name(&self, raw_name: &str) -> Option<(VehicleDefId, &VehicleDefinition)> {
        let id = self.id_by_name(raw_name)?;
        self.entries.get(&id).map(|e| (e.id, &e.def))
    }

    /// Look up `(VehicleDefId, &DynamicVehicleSpec)` by normalized name.
    #[must_use]
    pub fn get_spec_by_name(&self, raw_name: &str) -> Option<(VehicleDefId, &DynamicVehicleSpec)> {
        let id = self.id_by_name(raw_name)?;
        self.entries.get(&id).map(|e| (e.id, &e.spec))
    }

    /// Resolve a `vehicle_spawn` `vehicle_role` (e.g. `"tank"`) for `team`.
    ///
    /// Picks, in order: the lowest-ID definition declaring that `role` for `team`; the lowest-ID
    /// definition declaring the `role` with no `team`; then the definition named like the role
    /// (`"tank"`, `"transport_truck"`). `"truck"` aliases the `"transport_truck"` role. Map
    /// definitions are registered before the stock team definitions, so a map's own
    /// `role`/`team` vehicle wins.
    #[must_use]
    pub fn resolve_role(
        &self,
        raw_role: &str,
        team: Option<VehicleFaction>,
    ) -> Option<VehicleDefId> {
        let role = normalize_vehicle_name(raw_role);
        if role.is_empty() {
            return None;
        }
        let find = |role: &str, want_team: Option<VehicleFaction>| {
            self.entries
                .values()
                .find(|e| e.def.role.as_deref() == Some(role) && e.def.team == want_team)
                .map(|e| e.id)
        };
        let lookup = |role: &str| {
            team.and_then(|t| find(role, Some(t)))
                .or_else(|| find(role, None))
        };
        lookup(role.as_str())
            .or_else(|| {
                (role == "truck")
                    .then(|| lookup("transport_truck"))
                    .flatten()
            })
            .or_else(|| self.id_by_name(&role))
    }

    /// Convert any [`VehicleDefinition`] into a [`DynamicVehicleSpec`].
    #[must_use]
    pub fn to_vehicle_spec(&self, def: &VehicleDefinition) -> DynamicVehicleSpec {
        to_vehicle_spec(def)
    }

    /// Iterate over all registered definitions in ascending [`VehicleDefId`] order.
    pub fn iter(
        &self,
    ) -> impl Iterator<Item = (VehicleDefId, &VehicleDefinition, &DynamicVehicleSpec)> {
        self.entries.values().map(|e| (e.id, &e.def, &e.spec))
    }
}
