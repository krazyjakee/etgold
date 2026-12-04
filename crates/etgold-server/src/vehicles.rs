//! Server-authoritative Native drivable multi-crew vehicles & Tank Arena game host
//! (issue #58 / plan §7b).
//!
//! Provides:
//! - Map entity lump parsing for `vehicle_spawn` pads and Axis/Allies/DM player spawns.
//! - Shared seat management (`+activate` enter/exit with `find_clear_exit_origin`, `seat [N]` (1-based)
//!   switching, team ownership enforcement).
//! - Authoritative `bg_vmove` stepping at fixed `pmove_msec = 8` against [`CollisionWorld`],
//!   keeping `bg_pmove` bit-identical for infantry.
//! - Multi-crew combat:
//!   - **Tank seat 0 (Driver / Main Gunner):** tracked drive, turret slew, main cannon projectile /
//!     direct + explosive splash damage with reload cooldown.
//!   - **Tank seat 1 (Top MG Gunner):** independent turret-roof MG hitscan fire with heat /
//!     overheat lockout, exposed to enemy fire.
//!   - **Transport Truck seat 0 (Driver) + seats 1..=6 (Rear-Bed Passengers):** wheeled troop
//!     transport where passengers move with the truck, fire personal weapons, and bail out cleanly.
//! - Infantry: ET class loadouts (`SetWolfSpawnWeapons` from [`etgold_physics::bg_classes`]),
//!   limbo `team` / `class` selection (latched until the next spawn) and spectators, with
//!   `bg_pmove` owning the weapon state (switching, reloads, fire rate, ammo) and each fired
//!   round resolved as a per-weapon lag-compensated hitscan (#89).
//! - Engineer pliers/wrench repair, destruction/wreck ejection, and timed vehicle respawn.
//! - Rolling seat-parented antilag history (`<= MAX_ANTILAG_REWIND_MS`) for rewinding exposed
//!   occupant hitboxes during lag-compensated hit checks.
//! - [`TrackedEntity`] export with `vehicle_exposed_occupants` for [`crate::interest`] LOS
//!   filtering and coarse out-of-sight vehicle audio quantization.
//! - Explosive ordnance and class abilities (#137): networked `ET_MISSILE` grenades, rockets,
//!   rifle grenades, mortar shells, dynamite, satchels, landmines and smoke with ET:Legacy splash
//!   damage to players and vehicle hulls; medic / field ops packs, revives, regeneration and team
//!   max health; airstrikes and artillery; spawn protection, pain feedback and obituaries
//!   (`ordnance`, `combat`, `support` submodules).

mod combat;
/// Mountable `misc_mg42` emplacements (S3); lives in `src/mg42.rs`.
#[path = "mg42.rs"]
pub mod mg42;
/// `egw_objective` / cabinet glue (S2).
mod objective_hooks;
mod ordnance;
mod pads;
mod support;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use etgold_net::{
    CS_VEHICLE_DEFS_BASE, CS_VEHICLE_DEFS_END, EF_VEHICLE_SEATED, EntityState, MAX_PS_EVENTS,
    MAX_WEAPONS, NATIVE_MAX_CLIENTS, PlayerState, PlayerVehicleSeat, VehicleDefWireEntry,
    VehicleNetState, WIRE_MAX_VEHICLE_SEATS, angle2short, buttons,
    decode_vehicle_def_configstrings, encode_entity_vehicle_def_id, encode_entity_vehicle_seat,
    encode_player_vehicle_seat, encode_vehicle_def_configstrings, player_configstring_index,
    short2angle, vehicle_def_id_to_wire_u8,
};
use etgold_physics::bg_classes::{
    self, PC_COVERTOPS, PC_FIELDOPS, PC_MEDIC, SK_NUM_SKILLS, TEAM_ALLIES, TEAM_AXIS,
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_AMMO,
    WP_CARBINE, WP_COLT, WP_FG42, WP_FG42_SCOPE, WP_GARAND, WP_GARAND_SCOPE, WP_K43, WP_K43_SCOPE,
    WP_KAR98, WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER, WP_MEDIC_SYRINGE, WP_MEDKIT, WP_MOBILE_BROWNING,
    WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42, WP_MOBILE_MG42_SET, WP_MP34, WP_MP40, WP_PANZERFAUST,
    WP_SATCHEL_DET, WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};
use etgold_physics::{
    Buttons, CONTENTS_SOLID, ChargeTimes, CollisionWorld, DynamicVehicleSpec, ENTITYNUM_NONE,
    ENTITYNUM_WORLD, EV_FIRE_WEAPON, EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPONB, EntityFlags,
    LinkedEntity, MASK_PLAYERSOLID, MASK_SHOT, MASK_SOLID, MAX_VEHICLE_DEF_BYTES, OrientedBox,
    PERS_TEAM, PmFlags, PmType, PmoveConfig, PmoveInput, PmovePlayerState, PmoveWorld, STAND_MAXS,
    STAND_MINS, STAND_VIEWHEIGHT, STAT_HEALTH, SeatRole, TEAM_SPECTATOR, TraceResult, VehicleDefId,
    VehicleDefRegistry, VehicleDefinition, VehicleMoveInput, VehicleMoveState, VehicleType,
    VmoveConfig, WButtons, WP_NUM_WEAPONS, WeaponState, angle_vectors, approach_angle_deg,
    canonical_vehicle_def_hash, find_clear_exit_origin_with_spec, normalize_deg_360,
    normalize_vehicle_name, pmove, shortest_deg_delta, snap_vector,
    vehicle_cannon_muzzle_with_spec, vehicle_roof_exit_origin_with_spec,
    vehicle_seat_world_transform_with_spec, vehicle_spec, vehicle_top_mg_muzzle_with_spec,
    vehicle_world_bounds_with_spec, vmove_with_spec, weapon_entry,
};
use etgold_vfs::Vfs;
use glam::Vec3;

use self::combat::{DamageCause, FiredShot, bullet_means_of_death};
use self::ordnance::{
    Launch, LiveOrdnance, OrdnanceKind, OrdnanceSpec, OrdnanceState, PW_INVULNERABLE, PackKind,
    Path, TANK_SHELL_SPEED, means_of_death as mods, ordnance_spec,
};
use self::pads::VehiclePadSync;
use crate::error::ServerError;
use crate::game_abi::{GameEngineBridge, GameHost, HostCombatEvent, sanitized_player_name};
use crate::interest::{EntityTeam, TrackedEntity, quantize_out_of_sight_sound_origin};
use crate::territory::TerritoryClientSync;
use crate::timing::{MAX_ANTILAG_REWIND_MS, clamp_antilag_rewind_ms, native_pmove_config};
use crate::vote::CallVoteManager;
use crate::world::tokenize_entity_string;
use crate::world_bounds::BoundsVehicleObservation;

/// First entity slot reserved for Native drivable vehicles (leaves `0..128` for clients and
/// `128..512` for map triggers/inline models).
pub const VEHICLE_ENTITY_BASE: i32 = 512;

/// Distance (Quake units) from a vehicle hull centre within which `+activate` boards it. Boarding
/// is measured from the oriented hull surface ([`VEHICLE_ENTER_REACH`], #137); this centre radius
/// stays accepted as well because clients' board prompt still measures from the centre.
pub const VEHICLE_ENTER_RADIUS: f32 = 220.0;

/// Reach (Quake units) from a player's origin to the closest point of a vehicle's oriented hull
/// within which `+activate` boards it, so long hulls are as easy to board from the nose as from
/// the side (#137).
pub const VEHICLE_ENTER_REACH: f32 = 96.0;

/// Legacy centre-distance repair radius (Quake units). Repairs are measured from the oriented
/// hull surface instead ([`VEHICLE_REPAIR_REACH`], #137).
pub const VEHICLE_REPAIR_RADIUS: f32 = 180.0;

/// Reach (Quake units) from an engineer's origin to the closest point of a damaged vehicle's
/// oriented hull within which the pliers repair it (about 64 units of gap beyond the player box).
pub const VEHICLE_REPAIR_REACH: f32 = 80.0;

/// Engineer wrench repair rate in hull HP per second.
pub const VEHICLE_REPAIR_HP_PER_SEC: f32 = 40.0;

/// `WP_PLIERS` (`21` in both W:ET 2.60b and ET:Legacy) used for engineer wrench repair.
///
/// The Native host speaks the internal ET:Legacy `weapon_t` numbering on the wire (`ps.weapon`,
/// `ps.weapons`, `ammo[]` / `ammoclip[]`, `usercmd_t.weapon`, `team` command weapons): the same
/// numbering as the `etgold-physics` weapon / class tables, and the ETGold cgame treats an
/// `etgold_profile native` server as an ET:Legacy game module.
pub const WP_PLIERS: i32 = bg_classes::WP_PLIERS;

/// `WP_BINOCULARS`.
const WP_BINOCULARS: i32 = bg_classes::WP_BINOCULARS;

/// `persistant[PERS_SPAWN_COUNT]`: bumped on every spawn so the cgame adopts the spawn weapon
/// (`CG_Respawn`).
const PERS_SPAWN_COUNT: usize = 4;

/// Native has no XP / skill system yet: every player spawns with level-0 skills.
const NATIVE_SKILLS: [i32; SK_NUM_SKILLS] = [0; SK_NUM_SKILLS];

/// A class / weapon change selected within this long after spawning (before firing) re-equips
/// the player in place instead of waiting for the next spawn.
const SPAWN_LOADOUT_GRACE_MS: i32 = 3_000;

/// `Bullet_Endpos` trace distance for infantry bullets (doubled for scoped rifles).
const BULLET_RANGE: f32 = 8192.0;

/// `KNIFE_DIST`.
const KNIFE_RANGE: f32 = 48.0;

/// Internal bridge channel key for sending territory host events to `DedicatedServer`.
const TERRITORY_HOST_EVENT_KEY: &str = "__etgold_territory_event";

/// Internal bridge query prefix for syncing per-client territory spawn/supply state.
const TERRITORY_CLIENT_SYNC_PREFIX: &str = "etgold_territory_client:";

/// W:ET `PC_SOLDIER` player class ID (`0`).
const PC_SOLDIER: i32 = 0;

/// W:ET `PC_ENGINEER` player class ID (`2`), required for pliers/wrench vehicle repair.
pub const PC_ENGINEER: i32 = 2;

/// `HINT_NONE` (`hintType_t` = 0).
const HINT_NONE: i32 = 0;
/// `HINT_ACTIVATE` (`hintType_t` = 3): classic W:ET hand icon for interactable vehicles/objects.
const HINT_ACTIVATE: i32 = 3;
/// `HINT_BUILD` (`hintType_t` = 38): engineer wrench repair indicator for damaged vehicles.
const HINT_BUILD: i32 = 38;

/// Maximum trace range (Quake units) for Tank main cannon, top MG, and passenger personal weapons.
pub const VEHICLE_WEAPON_MAX_RANGE: f32 = 24_000.0;

/// Floor (ms) on a seated truck-bed passenger's fire interval; above it the held weapon's own
/// `nextShotTime` applies (unseated infantry fire through `bg_pmove`).
const PASSENGER_WEAPON_INTERVAL_MS: i32 = 50;

/// Minimum cooldown (ms) between voluntary `team` switches to prevent instant-heal spamming.
const TEAM_SWITCH_COOLDOWN_MS: i32 = 5_000;

/// Upper bound on queued [`HostCombatEvent`] records awaiting [`GameHost::drain_combat_events`].
const MAX_PENDING_COMBAT_EVENTS: usize = 1024;

/// Maximum entries retained in each vehicle's antilag rewind ring (~500 ms at 20 Hz + margin).
const MAX_ANTILAG_SAMPLES: usize = 32;

/// Loaded map vehicle definitions (`vehicles/*.vehicle.toml`) pairing a [`VehicleDefRegistry`]
/// with shared [`DynamicVehicleSpec`] handles and source VFS paths (#168).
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

fn legacy_vehicle_type_for_spec(spec: &DynamicVehicleSpec) -> VehicleType {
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

/// Parsed `vehicle_spawn` map entity definition.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleSpawnDef {
    /// Legacy built-in archetype (`Tank` or `TransportTruck`; class fallback for custom vehicles).
    pub vehicle_type: VehicleType,
    /// Stable registry vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub def_id: VehicleDefId,
    /// Normalized lowercase vehicle definition name (e.g. `"tank"`, `"transport_truck"`, `"jeep"`).
    pub vehicle_type_name: String,
    /// Initial team ownership (`Neutral`, `Axis`, or `Allies`).
    pub team: EntityTeam,
    /// Spawn origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Initial hull yaw angle in degrees.
    pub yaw_deg: f32,
    /// Delay in milliseconds after destruction before respawning.
    pub respawn_ms: i32,
    /// `team "owner"`: the pad belongs to whoever currently owns [`Self::region_id`] (a neutral
    /// region spawns nothing).
    pub team_owner: bool,
    /// Optional territory region the pad belongs to (`region_id` key). A region disabled by the
    /// small-population layout disables the pad.
    pub region_id: Option<String>,
    /// Optional `egw_objective` gate (`objective_id` key): the pad only (re)spawns while
    /// `MapObjectives::is_operational(id)`.
    pub objective_id: Option<String>,
}

impl VehicleSpawnDef {
    /// `true` when the pad's spawning depends on territory ownership, a region or an objective,
    /// so it is driven by the pad sync in `run_frame` instead of spawning unconditionally.
    #[must_use]
    pub fn is_gated(&self) -> bool {
        self.team_owner || self.region_id.is_some() || self.objective_id.is_some()
    }
}

/// Parse the `vehicle_spawn` pad-gating keys (`team "owner"`, `region_id`, `objective_id`).
fn parse_vehicle_pad_keys(
    props: &HashMap<String, String>,
    origin: Vec3,
    warn: bool,
) -> (bool, Option<String>, Option<String>) {
    let non_empty = |key: &str| {
        props
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>())
    };
    let team_owner = props
        .get("team")
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("owner"));
    let region_id = non_empty("region_id");
    let objective_id = non_empty("objective_id");
    if warn && team_owner && region_id.is_none() {
        tracing::warn!(
            ?origin,
            "vehicle_spawn with team \"owner\" has no region_id; the pad will never spawn"
        );
    }
    (team_owner, region_id, objective_id)
}

/// Parsed player spawn point from the map entity lump.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerSpawnDef {
    /// Spawn team (`Neutral` for `info_player_deathmatch`).
    pub team: EntityTeam,
    /// Spawn origin in Z-up Quake units.
    pub origin: Vec3,
    /// Initial facing yaw in degrees.
    pub yaw_deg: f32,
}

/// Kind of vehicle audio event emitted by the simulation for spatial/LOS sound routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleSoundKind {
    /// Engine idle/drive rumble.
    Engine,
    /// Tank main cannon blast.
    MainCannonFire,
    /// Tank top-mounted MG shot.
    TopMgFire,
    /// Vehicle destruction explosion.
    Explosion,
    /// Engineer wrench repair tick.
    Repair,
}

/// Vehicle sound cue emitted on a tick, supporting coarse out-of-sight quantization (plan §10.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleSoundEvent {
    /// Source vehicle entity number.
    pub vehicle_entity_num: i32,
    /// Audio cue type.
    pub kind: VehicleSoundKind,
    /// True Z-up world origin of the sound.
    pub origin: Vec3,
    /// Server timestamp in milliseconds.
    pub server_time_ms: i32,
}

impl VehicleSoundEvent {
    /// Return the exact origin when the vehicle is in line of sight, or a coarsely quantized
    /// position (`COARSE_SOUND_QUANT_STEP = 128`) when occluded (plan §7b.3, §10.2).
    #[must_use]
    pub fn origin_for_observer(&self, vehicle_visible: bool) -> Vec3 {
        if vehicle_visible {
            self.origin
        } else {
            quantize_out_of_sight_sound_origin(self.origin)
        }
    }
}

/// Historical vehicle & exposed-occupant pose sample for lag-compensated hit rewinding.
#[derive(Debug, Clone, Copy)]
pub struct VehicleAntilagSample {
    /// Server timestamp in milliseconds.
    pub server_time_ms: i32,
    /// Hull origin at `server_time_ms`.
    pub hull_origin: Vec3,
    /// World AABB bounds `(mins, maxs)` at `server_time_ms`.
    pub hull_bounds: (Vec3, Vec3),
    /// Inline exposed occupant positions `(client_num, seat_index, world_origin)`.
    pub exposed_occupants: [(i32, u8, Vec3); WIRE_MAX_VEHICLE_SEATS],
    /// Number of valid populated entries in [`Self::exposed_occupants`].
    pub exposed_occupant_count: u8,
}

impl VehicleAntilagSample {
    /// Borrow the active exposed occupant entries `(client_num, seat_index, world_origin)`.
    #[must_use]
    pub fn exposed_occupants_slice(&self) -> &[(i32, u8, Vec3)] {
        let count = usize::from(self.exposed_occupant_count).min(WIRE_MAX_VEHICLE_SEATS);
        &self.exposed_occupants[..count]
    }
}

/// Live server-side state for one drivable vehicle instance.
#[derive(Debug, Clone)]
pub struct ServerVehicle {
    /// Networked entity slot (`VEHICLE_ENTITY_BASE + index`).
    pub entity_num: i32,
    /// Stable data-driven vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub def_id: VehicleDefId,
    /// Authoritative runtime specification loaded from [`VehicleDefRegistry`].
    pub spec: Arc<DynamicVehicleSpec>,
    /// Original spawn pad parameters used for respawning after destruction.
    pub spawn: VehicleSpawnDef,
    /// Active team affiliation (inherited from `spawn.team`, or neutral until captured/entered).
    pub team: EntityTeam,
    /// Deterministic `bg_vmove` kinematic state.
    pub move_state: VehicleMoveState,
    /// Current hull health (`0` when destroyed wreck).
    pub health: i32,
    /// Occupant client slot per seat (`0..seats.len()`).
    pub occupants: [Option<i32>; WIRE_MAX_VEHICLE_SEATS],
    /// Server timestamp when the main cannon is next ready to fire.
    pub cannon_ready_time: i32,
    /// Server timestamp when the top MG can next fire.
    pub top_mg_next_fire_time: i32,
    /// Accumulated top MG heat (`0.0..=255.0`).
    pub top_mg_heat: f32,
    /// `true` while the top MG is locked out due to overheating.
    pub top_mg_overheated: bool,
    /// Transient flag: main cannon fired during the latest tick.
    pub cannon_fired_this_tick: bool,
    /// Transient flag: top MG fired during the latest tick.
    pub mg_fired_this_tick: bool,
    /// Server timestamp when a destroyed wreck respawns (`0` while intact).
    pub respawn_at_ms: i32,
    /// Fractional repair HP accumulator for smooth engineer wrench repairs.
    pub repair_remainder: f32,
    /// Rolling antilag history ring for hull & seat-parented occupant hitboxes.
    pub antilag_history: VecDeque<VehicleAntilagSample>,
    /// Client slot whose command clock last drove `move_state.command_time` (`None` if empty).
    last_driver: Option<i32>,
    /// `true` while a gated pad (`team "owner"`, `region_id`, `objective_id`) holds no vehicle:
    /// the slot is unlinked, absent from snapshots and treated as destroyed.
    pub dormant: bool,
    /// Last region owner seen by the pad sync for `team "owner"` pads (`None` until known).
    pad_owner: Option<EntityTeam>,
    /// Server time of the last frame with any occupant (orphaned-vehicle abandonment).
    last_occupied_ms: i32,
}

impl ServerVehicle {
    /// Spawn an intact [`ServerVehicle`] from a built-in `spawn` at `level_time`.
    #[must_use]
    pub fn from_spawn(entity_num: i32, spawn: VehicleSpawnDef, level_time: i32) -> Self {
        let builtins = LoadedVehicleDefs::with_builtins();
        let fallback_id = VehicleDefId::from_vehicle_type(spawn.vehicle_type);
        let spec = builtins
            .spec_arc(spawn.def_id)
            .or_else(|| builtins.spec_arc(fallback_id))
            .unwrap_or_else(|| {
                Arc::new(DynamicVehicleSpec::from_static(vehicle_spec(
                    spawn.vehicle_type,
                )))
            });
        Self::from_spawn_with_spec(entity_num, spawn, spec, level_time)
    }

    /// Spawn an intact [`ServerVehicle`] from `spawn` and its resolved [`DynamicVehicleSpec`].
    #[must_use]
    pub fn from_spawn_with_spec(
        entity_num: i32,
        spawn: VehicleSpawnDef,
        spec: Arc<DynamicVehicleSpec>,
        level_time: i32,
    ) -> Self {
        let def_id = spawn.def_id;
        let max_health = spec.max_health;
        Self {
            entity_num,
            def_id,
            spec,
            team: spawn.team,
            move_state: VehicleMoveState::spawn(
                spawn.vehicle_type,
                spawn.origin,
                spawn.yaw_deg,
                level_time,
            ),
            health: max_health,
            occupants: [None; WIRE_MAX_VEHICLE_SEATS],
            cannon_ready_time: level_time,
            top_mg_next_fire_time: level_time,
            top_mg_heat: 0.0,
            top_mg_overheated: false,
            cannon_fired_this_tick: false,
            mg_fired_this_tick: false,
            respawn_at_ms: 0,
            repair_remainder: 0.0,
            antilag_history: VecDeque::with_capacity(MAX_ANTILAG_SAMPLES),
            last_driver: None,
            dormant: false,
            pad_owner: None,
            last_occupied_ms: level_time,
            spawn,
        }
    }

    /// `true` when the vehicle exists in the world (intact or wreck), i.e. not a dormant pad.
    #[must_use]
    pub const fn is_present(&self) -> bool {
        !self.dormant
    }

    /// Remove the vehicle from the world, leaving its pad dormant until `respawn_at_ms`. The
    /// caller unlinks the entity. Occupants must already have been ejected.
    fn make_dormant(&mut self, respawn_at_ms: i32) {
        self.dormant = true;
        self.health = 0;
        self.move_state.destroyed = true;
        self.move_state.velocity = Vec3::ZERO;
        self.occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        self.last_driver = None;
        self.respawn_at_ms = respawn_at_ms.max(1);
        self.antilag_history.clear();
    }

    /// Number of valid seats on this vehicle.
    #[must_use]
    pub fn seat_count(&self) -> usize {
        self.spec.seats.len()
    }

    /// Returns `true` when at least one seat is currently occupied.
    #[must_use]
    pub fn has_any_occupant(&self) -> bool {
        let count = self.seat_count().min(WIRE_MAX_VEHICLE_SEATS);
        self.occupants[..count].iter().any(Option::is_some)
    }

    /// Returns `true` when any dedicated `SeatRole::Gunner` seat is currently occupied.
    #[must_use]
    fn has_occupied_gunner_seat(&self) -> bool {
        self.spec.seats.iter().enumerate().any(|(idx, seat)| {
            seat.role == SeatRole::Gunner && self.occupants.get(idx).copied().flatten().is_some()
        })
    }

    /// Returns `true` when this vehicle is stationary, grounded, unoccupied by a driver, and has
    /// no active settling left so `run_frame` can skip `vmove` and `link_entity`.
    #[must_use]
    fn can_sleep(&self) -> bool {
        if self.occupants[0].is_some() || !self.move_state.grounded {
            return false;
        }
        if self.move_state.velocity.length_squared() >= 1.0 {
            return false;
        }
        if !self.spec.tracked && self.move_state.steer_angle_deg.abs() >= 0.1 {
            return false;
        }
        let has_top_gunner = self.has_occupied_gunner_seat();
        let mg_base_yaw = if self.spec.turret_slew_deg_per_sec > 0.0 {
            self.move_state.turret_yaw
        } else {
            self.move_state.hull_angles.y
        };
        !(!has_top_gunner
            && self.spec.top_mg_damage > 0
            && (shortest_deg_delta(self.move_state.top_mg_yaw, mg_base_yaw).abs() >= 0.1
                || self.move_state.top_mg_pitch.abs() >= 0.1))
    }

    /// Returns `true` when destroyed (wreck awaiting respawn).
    #[must_use]
    pub const fn is_destroyed(&self) -> bool {
        self.move_state.destroyed || self.health <= 0
    }

    /// Find the lowest free seat index, if any.
    #[must_use]
    pub fn first_free_seat(&self) -> Option<u8> {
        let count = self.seat_count().min(WIRE_MAX_VEHICLE_SEATS);
        (0..count)
            .find(|&i| self.occupants[i].is_none())
            .map(|i| i as u8)
    }

    /// Check whether `team` is allowed to board this vehicle.
    #[must_use]
    pub fn can_team_enter(&self, team: EntityTeam) -> bool {
        if self.is_destroyed() {
            return false;
        }
        if self.team != EntityTeam::Neutral && team != EntityTeam::Neutral && self.team != team {
            return false;
        }
        true
    }

    /// Effective team of the vehicle (team lock if set, otherwise derived from active crew).
    #[must_use]
    pub fn effective_team(&self, player_teams: &HashMap<i32, EntityTeam>) -> EntityTeam {
        if self.team != EntityTeam::Neutral {
            return self.team;
        }
        for occ in self.occupants.iter().take(self.seat_count()).flatten() {
            if let Some(&t) = player_teams.get(occ)
                && t != EntityTeam::Neutral
            {
                return t;
            }
        }
        EntityTeam::Neutral
    }

    /// List client numbers of currently exposed occupants (mounted gunners, open passengers).
    #[must_use]
    pub fn exposed_occupants(&self) -> Vec<i32> {
        let mut out = Vec::new();
        for (idx, seat) in self.spec.seats.iter().enumerate() {
            if seat.exposed
                && let Some(client_num) = self.occupants.get(idx).copied().flatten()
            {
                out.push(client_num);
            }
        }
        out
    }

    /// Record the current hull and exposed-occupant positions into the antilag rewind ring.
    pub fn record_antilag_sample(&mut self, server_time_ms: i32) {
        let mut exposed = [(ENTITYNUM_NONE, 0u8, Vec3::ZERO); WIRE_MAX_VEHICLE_SEATS];
        let mut count = 0usize;
        for (idx, seat) in self.spec.seats.iter().enumerate() {
            if seat.exposed
                && count < WIRE_MAX_VEHICLE_SEATS
                && let Some(client_num) = self.occupants.get(idx).copied().flatten()
                && let Some(pose) =
                    vehicle_seat_world_transform_with_spec(&self.move_state, &self.spec, idx as u8)
            {
                exposed[count] = (client_num, idx as u8, pose.origin);
                count += 1;
            }
        }
        if self.antilag_history.len() >= MAX_ANTILAG_SAMPLES {
            self.antilag_history.pop_front();
        }
        self.antilag_history.push_back(VehicleAntilagSample {
            server_time_ms,
            hull_origin: self.move_state.origin,
            hull_bounds: vehicle_world_bounds_with_spec(&self.move_state, &self.spec),
            exposed_occupants: exposed,
            exposed_occupant_count: count as u8,
        });
    }

    /// Look up the closest historical sample at `target_time_ms` (clamped by
    /// [`MAX_ANTILAG_REWIND_MS`]).
    #[must_use]
    pub fn sample_antilag_at(
        &self,
        now_ms: i32,
        target_time_ms: i32,
    ) -> Option<&VehicleAntilagSample> {
        let min_allowed = now_ms.saturating_sub(MAX_ANTILAG_REWIND_MS);
        let clamped_time = target_time_ms.clamp(min_allowed, now_ms);
        self.antilag_history
            .iter()
            .min_by_key(|s| (s.server_time_ms - clamped_time).abs())
    }

    /// Encode this vehicle into a [`VehicleNetState`] for snapshot replication.
    #[must_use]
    pub fn to_net_state(&self, level_time: i32) -> VehicleNetState {
        let spec = &self.spec;
        let mut occ_bytes = [None; WIRE_MAX_VEHICLE_SEATS];
        for (idx, slot) in self.occupants.iter().enumerate().take(spec.seats.len()) {
            if let Some(c) = slot
                && *c >= 0
                && (*c as usize) < NATIVE_MAX_CLIENTS
            {
                occ_bytes[idx] = Some(*c as u8);
            }
        }

        let cannon_reload_byte =
            if spec.main_cannon_reload_ms <= 0 || level_time >= self.cannon_ready_time {
                255
            } else {
                let remaining = (self.cannon_ready_time - level_time).max(0) as f32;
                let frac = 1.0 - (remaining / (spec.main_cannon_reload_ms as f32)).clamp(0.0, 1.0);
                (frac * 255.0).round().clamp(0.0, 255.0) as u8
            };

        let wire_type_id = vehicle_def_id_to_wire_u8(self.def_id.0)
            .unwrap_or_else(|| self.move_state.vehicle_type.to_wire_u8());

        VehicleNetState {
            entity_num: self.entity_num,
            vehicle_type_id: wire_type_id,
            team_num: team_to_wire(self.team),
            origin: self.move_state.origin,
            velocity: self.move_state.velocity,
            hull_angles: self.move_state.hull_angles,
            turret_pitch: self.move_state.turret_pitch,
            turret_yaw: self.move_state.turret_yaw,
            steer_angle_deg: self.move_state.steer_angle_deg,
            top_mg_pitch: self.move_state.top_mg_pitch,
            top_mg_yaw: self.move_state.top_mg_yaw,
            wheel_spin_deg: self.move_state.wheel_spin_deg,
            health: self.health.clamp(0, spec.max_health),
            max_health: spec.max_health,
            forward_speed: self.move_state.forward_speed(),
            seat_count: spec.seats.len() as u8,
            occupants: occ_bytes,
            cannon_reload_byte,
            top_mg_heat: self.top_mg_heat.round().clamp(0.0, 255.0) as u8,
            cannon_ready_time: self.cannon_ready_time,
            respawn_time: self.respawn_at_ms,
            destroyed: self.is_destroyed(),
            mg_overheated: self.top_mg_overheated,
            cannon_firing: self.cannon_fired_this_tick,
            mg_firing: self.mg_fired_this_tick,
        }
    }

    /// Encode this vehicle into a networked [`EntityState`].
    #[must_use]
    pub fn to_entity_state(&self, level_time: i32) -> EntityState {
        let solid = encode_box_solid(self.spec.hull_mins, self.spec.hull_maxs);
        let mut es = self
            .to_net_state(level_time)
            .to_entity_state(level_time, solid);
        let _ = encode_entity_vehicle_def_id(&mut es, self.def_id.0);
        es
    }

    /// Build a [`LinkedEntity`] collider representing this vehicle hull in [`CollisionWorld`].
    ///
    /// The hull is marked as an oriented box ([`etgold_physics::mark_oriented_hull_entity`]) so
    /// player and vehicle traces collide with the hull rotated by its angles, exactly like client
    /// prediction's [`etgold_physics::DynamicEntityCollider::OrientedBox`] (#86, #87).
    #[must_use]
    pub fn to_linked_entity(&self) -> LinkedEntity {
        let (abs_mins, abs_maxs) = vehicle_world_bounds_with_spec(&self.move_state, &self.spec);
        let mut linked = LinkedEntity {
            entity_num: self.entity_num,
            origin: self.move_state.origin,
            angles_deg: self.move_state.hull_angles,
            mins: self.spec.hull_mins,
            maxs: self.spec.hull_maxs,
            // `SV_LinkEntity` pads `absmin` / `absmax` by one unit for epsilon-clipped traces.
            abs_mins: abs_mins - Vec3::ONE,
            abs_maxs: abs_maxs + Vec3::ONE,
            contents: CONTENTS_SOLID,
            inline_model: None,
            owner_num: ENTITYNUM_NONE,
            linked: true,
        };
        etgold_physics::mark_oriented_hull_entity(&mut linked);
        linked
    }

    /// Reset this vehicle back to intact state at its original [`VehicleSpawnDef`].
    pub fn respawn(&mut self, level_time: i32) {
        self.team = self.spawn.team;
        self.move_state = VehicleMoveState::spawn(
            self.spawn.vehicle_type,
            self.spawn.origin,
            self.spawn.yaw_deg,
            level_time,
        );
        self.health = self.spec.max_health;
        self.occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        self.cannon_ready_time = level_time;
        self.top_mg_next_fire_time = level_time;
        self.top_mg_heat = 0.0;
        self.top_mg_overheated = false;
        self.cannon_fired_this_tick = false;
        self.mg_fired_this_tick = false;
        self.respawn_at_ms = 0;
        self.repair_remainder = 0.0;
        self.antilag_history.clear();
        self.last_driver = None;
        self.dormant = false;
        self.last_occupied_ms = level_time;
    }

    /// [`Self::respawn`] as `team` (the pad's current owner for `team "owner"` pads).
    pub fn respawn_as(&mut self, level_time: i32, team: EntityTeam) {
        self.respawn(level_time);
        self.team = team;
    }
}

/// Parse all `vehicle_spawn` entities from an id Tech 3 / `.egw` entity lump string without a
/// custom [`VehicleDefRegistry`] (used for map-mode auto-detection before VFS vehicle defs are
/// loaded).
#[must_use]
pub fn parse_vehicle_spawns(entity_string: &str) -> Vec<VehicleSpawnDef> {
    let mut spawns = Vec::new();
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
            .filter(|s| !s.is_empty());
        let vtype = raw_name
            .and_then(VehicleType::parse)
            .unwrap_or(VehicleType::Tank);
        let def_id = VehicleDefId::from_vehicle_type(vtype);
        let vehicle_type_name = raw_name
            .map(normalize_vehicle_name)
            .unwrap_or_else(|| vtype.as_str().to_owned());
        let team = props
            .get("team")
            .map(|s| parse_team(s))
            .unwrap_or(EntityTeam::Neutral);
        let origin = props
            .get("origin")
            .and_then(|s| parse_vec3(s))
            .unwrap_or(Vec3::ZERO);
        let yaw_deg = props
            .get("angle")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let respawn_ms = props
            .get("respawn_time")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(vehicle_spec(vtype).default_respawn_ms, |secs| {
                (secs * 1000.0).round() as i32
            });
        let (team_owner, region_id, objective_id) = parse_vehicle_pad_keys(&props, origin, false);

        spawns.push(VehicleSpawnDef {
            vehicle_type: vtype,
            def_id,
            vehicle_type_name,
            team,
            origin,
            yaw_deg,
            respawn_ms,
            team_owner,
            region_id,
            objective_id,
        });
    }
    spawns
}

/// Parse `vehicle_spawn` entities against `registry`, accepting any registered vehicle name
/// (built-in or custom) and skipping unknown `vehicle_type` values with a warning (#168).
#[must_use]
pub fn parse_vehicle_spawns_with_registry(
    entity_string: &str,
    registry: &VehicleDefRegistry,
) -> Vec<VehicleSpawnDef> {
    let mut spawns = Vec::new();
    for props in parse_entity_blocks(entity_string) {
        let Some(classname) = props.get("classname") else {
            continue;
        };
        if !classname.eq_ignore_ascii_case("vehicle_spawn") {
            continue;
        }
        let origin = props
            .get("origin")
            .and_then(|s| parse_vec3(s))
            .unwrap_or(Vec3::ZERO);
        let raw_name = props
            .get("vehicle_type")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("tank");
        let Some((def_id, spec)) = registry.get_spec_by_name(raw_name) else {
            tracing::warn!(
                vehicle_type = %raw_name,
                ?origin,
                "skipping vehicle_spawn with unknown vehicle_type"
            );
            continue;
        };
        let vtype = legacy_vehicle_type_for_spec(spec);
        let team = props
            .get("team")
            .map(|s| parse_team(s))
            .unwrap_or(EntityTeam::Neutral);
        let yaw_deg = props
            .get("angle")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let respawn_ms = props
            .get("respawn_time")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(spec.default_respawn_ms, |secs| {
                (secs * 1000.0).round() as i32
            });
        let (team_owner, region_id, objective_id) = parse_vehicle_pad_keys(&props, origin, true);

        spawns.push(VehicleSpawnDef {
            vehicle_type: vtype,
            def_id,
            vehicle_type_name: spec.name.clone(),
            team,
            origin,
            yaw_deg,
            respawn_ms,
            team_owner,
            region_id,
            objective_id,
        });
    }
    spawns
}

/// Parse player spawn entities (`team_CTF_redspawn`, `team_CTF_bluespawn`,
/// `info_player_deathmatch`) from a map entity lump string.
#[must_use]
pub fn parse_player_spawns(entity_string: &str) -> Vec<PlayerSpawnDef> {
    let mut out = Vec::new();
    for props in parse_entity_blocks(entity_string) {
        let Some(classname) = props.get("classname") else {
            continue;
        };
        let team = if classname.eq_ignore_ascii_case("team_CTF_redspawn") {
            EntityTeam::Axis
        } else if classname.eq_ignore_ascii_case("team_CTF_bluespawn") {
            EntityTeam::Allies
        } else if classname.eq_ignore_ascii_case("info_player_deathmatch") {
            EntityTeam::Neutral
        } else {
            continue;
        };
        let origin = props
            .get("origin")
            .and_then(|s| parse_vec3(s))
            .unwrap_or(Vec3::ZERO);
        let yaw_deg = props
            .get("angle")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        out.push(PlayerSpawnDef {
            team,
            origin,
            yaw_deg,
        });
    }
    out
}

fn parse_entity_blocks(entity_string: &str) -> Vec<HashMap<String, String>> {
    let tokens = tokenize_entity_string(entity_string);
    let mut blocks = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i] != "{" {
            i += 1;
            continue;
        }
        i += 1;
        let mut map = HashMap::new();
        while i < tokens.len() && tokens[i] != "}" {
            let key = tokens[i].to_ascii_lowercase();
            i += 1;
            if i < tokens.len() && tokens[i] != "}" {
                let val = tokens[i].clone();
                i += 1;
                map.insert(key, val);
            }
        }
        if i < tokens.len() && tokens[i] == "}" {
            i += 1;
        }
        if !map.is_empty() {
            blocks.push(map);
        }
    }
    blocks
}

fn parse_team(raw: &str) -> EntityTeam {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("axis") || t.eq_ignore_ascii_case("red") || t == "1" {
        EntityTeam::Axis
    } else if t.eq_ignore_ascii_case("allies") || t.eq_ignore_ascii_case("blue") || t == "2" {
        EntityTeam::Allies
    } else {
        EntityTeam::Neutral
    }
}

fn parse_player_class(raw: &str) -> Option<i32> {
    let c = raw.trim();
    if c.eq_ignore_ascii_case("soldier") || c.eq_ignore_ascii_case("s") || c == "0" {
        Some(PC_SOLDIER)
    } else if c.eq_ignore_ascii_case("medic") || c.eq_ignore_ascii_case("m") || c == "1" {
        Some(PC_MEDIC)
    } else if c.eq_ignore_ascii_case("engineer")
        || c.eq_ignore_ascii_case("eng")
        || c.eq_ignore_ascii_case("e")
        || c == "2"
    {
        Some(PC_ENGINEER)
    } else if c.eq_ignore_ascii_case("fieldops")
        || c.eq_ignore_ascii_case("fops")
        || c.eq_ignore_ascii_case("f")
        || c == "3"
    {
        Some(PC_FIELDOPS)
    } else if c.eq_ignore_ascii_case("covertops")
        || c.eq_ignore_ascii_case("cov")
        || c.eq_ignore_ascii_case("c")
        || c == "4"
    {
        Some(PC_COVERTOPS)
    } else {
        None
    }
}

/// Team requested by a `team` client command (`G_TeamDataForString`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TeamChoice {
    /// A playing team.
    Team(EntityTeam),
    /// `team s` / `spectator`.
    Spectator,
    /// `team auto` / `a`: the team with fewer players.
    Auto,
}

/// Parse the `team` command's first argument: limbo's `r` / `b` / `s`, team names, `1` / `2` /
/// `3`, or `auto`. Anything else is ignored.
fn parse_team_command(raw: &str) -> Option<TeamChoice> {
    let t = raw.trim();
    let is = |names: &[&str]| names.iter().any(|n| t.eq_ignore_ascii_case(n));
    if is(&["r", "red", "axis", "1"]) {
        Some(TeamChoice::Team(EntityTeam::Axis))
    } else if is(&["b", "blue", "allies", "2"]) {
        Some(TeamChoice::Team(EntityTeam::Allies))
    } else if is(&["s", "spec", "spectator", "3"]) {
        Some(TeamChoice::Spectator)
    } else if is(&["a", "auto"]) {
        Some(TeamChoice::Auto)
    } else {
        None
    }
}

/// Parse an untrusted weapon-number argument (`Q_atoi`): anything that is not a real
/// `weapon_t` is `WP_NONE` (`0`, "use the class default").
fn parse_weapon_arg(raw: &str) -> i32 {
    raw.trim().parse::<i32>().map_or(0, sanitize_weapon)
}

/// An untrusted weapon number as a real `weapon_t`, else `WP_NONE`.
const fn sanitize_weapon(weapon: i32) -> i32 {
    if weapon > 0 && weapon < WP_NUM_WEAPONS as i32 {
        weapon
    } else {
        0
    }
}

/// Publish `client_num`'s player-info configstring (`n` name, `t` team, `c` class) using
/// [`player_configstring_index`] so slots `0..64` write to `CS_PLAYERS` (`689..753`) and Native
/// slots `64..128` write to `CS_PLAYERS_EXT` (`960..1024`) (#70). `team_wire` is the wire
/// `team_t` ([`TEAM_SPECTATOR`] for spectators).
fn publish_player_info(
    engine: &mut dyn GameEngineBridge,
    client_num: i32,
    team_wire: i32,
    player_class: i32,
) {
    let Some(cs_idx) = usize::try_from(client_num)
        .ok()
        .and_then(player_configstring_index)
    else {
        return;
    };
    let name = sanitized_player_name(engine, client_num);
    let value = format!("n\\{name}\\t\\{team_wire}\\c\\{player_class}");
    engine.set_configstring(cs_idx, &value);
}

const fn team_to_wire(team: EntityTeam) -> i32 {
    match team {
        EntityTeam::Neutral => 0,
        EntityTeam::Axis => 1,
        EntityTeam::Allies => 2,
    }
}

fn parse_vec3(raw: &str) -> Option<Vec3> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    let z = parts.next()?.parse::<f32>().ok()?;
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some(Vec3::new(x, y, z))
    } else {
        None
    }
}

/// Pack `(mins, maxs)` into `entityState_t.solid` (`SV_LinkEntity` layout).
///
/// The packing only carries a square footprint, so it uses the inscribed half-width (smallest
/// X/Y extent): a decoder that does not know vehicles never gets an invisible square wall around
/// a long hull, while ETGold clients rebuild the exact oriented vehicle hull from `ET_VEHICLE` +
/// `modelindex` (#86, #87). Player boxes (`±18`) pack exactly as before.
fn encode_box_solid(mins: Vec3, maxs: Vec3) -> i32 {
    let half_x = mins.x.abs().min(maxs.x.abs());
    let half_y = mins.y.abs().min(maxs.y.abs());
    let x = (half_x.min(half_y) as i32).clamp(1, 255);
    let zd = ((-mins.z) as i32).clamp(1, 255);
    let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
    (zu << 16) | (zd << 8) | x
}

#[inline]
fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

#[inline]
fn weapon_slot(index: i32) -> usize {
    usize::try_from(index)
        .ok()
        .filter(|&i| i < MAX_WEAPONS)
        .unwrap_or(0)
}

/// Copy the pmove-owned weapon, event and stat state into the networked playerstate so the
/// client's prediction resumes from exactly the server's state (`BG_PlayerStateToEntityState`'s
/// playerstate half). `stats[STAT_HEALTH]` stays host-authoritative (`health`).
fn sync_pmove_weapon_state(pm: &PmovePlayerState, wire: &mut PlayerState, health: i32) {
    wire.weapon = pm.weapon;
    wire.weaponstate = pm.weaponstate;
    wire.next_weapon = pm.next_weapon;
    wire.weapon_time = pm.weapon_time;
    wire.weapon_delay = pm.weapon_delay;
    wire.grenade_time_left = pm.grenade_time_left;
    wire.weap_anim = pm.weap_anim;
    wire.weapons = pm.weapons;
    for (dst, &src) in wire.ammo.iter_mut().zip(pm.ammo.iter()) {
        *dst = clamp_i16(src);
    }
    for (dst, &src) in wire.ammoclip.iter_mut().zip(pm.ammoclip.iter()) {
        *dst = clamp_i16(src);
    }
    wire.aim_spread_scale = pm.aim_spread_scale;
    wire.cur_weap_heat = pm.cur_weap_heat;
    wire.class_weapon_time = pm.class_weapon_time;
    wire.event_sequence = pm.event_sequence;
    wire.events[..MAX_PS_EVENTS].copy_from_slice(&pm.events);
    wire.event_parms[..MAX_PS_EVENTS].copy_from_slice(&pm.event_parms);
    for (dst, &src) in wire.stats.iter_mut().zip(pm.stats.iter()) {
        *dst = clamp_i16(src);
    }
    wire.stats[STAT_HEALTH] = clamp_i16(health);
}

/// `true` for the predictable events `PM_Weapon` raises when a shot leaves the weapon.
const fn is_fire_event(event: i32) -> bool {
    matches!(
        event,
        EV_FIRE_WEAPON | EV_FIRE_WEAPONB | EV_FIRE_WEAPON_LASTSHOT
    )
}

/// Closest point to `point` on `vehicle`'s oriented hull (`point` itself when inside), or `None`
/// for non-finite input. Boarding, repair and explosive splash measure from the hull surface
/// instead of the centre so long hulls behave the same from every side (#137).
fn hull_closest_point(vehicle: &ServerVehicle, point: Vec3) -> Option<Vec3> {
    if !point.is_finite() {
        return None;
    }
    let obb = OrientedBox::new(
        vehicle.move_state.origin,
        vehicle.move_state.hull_angles,
        vehicle.spec.hull_mins,
        vehicle.spec.hull_maxs,
    )?;
    let rel = point - obb.center;
    let mut closest = obb.center;
    for (axis, half) in obb.axes.iter().zip(obb.half_extents.to_array()) {
        closest += *axis * rel.dot(*axis).clamp(-half, half);
    }
    closest.is_finite().then_some(closest)
}

/// Line of sight from `eye` to the surface point `surface` of the vehicle `vehicle_ent`
/// (the trace stops a couple of units short so the hull itself never blocks it).
fn hull_point_visible(
    world: &dyn CollisionWorld,
    eye: Vec3,
    surface: Vec3,
    vehicle_ent: i32,
) -> bool {
    let toward_eye = (eye - surface).normalize_or_zero();
    let tr = world.trace_world_and_entities(
        eye,
        surface + toward_eye * 2.0,
        Vec3::ZERO,
        Vec3::ZERO,
        vehicle_ent,
        MASK_SOLID,
        false,
    );
    !tr.start_solid && !tr.all_solid && tr.fraction >= 1.0
}

/// Hitscan parameters of an infantry bullet weapon: ET:Legacy `weaponTable` `damage` /
/// `spread` and the `FireWeapon` / `Bullet_Fire` rules (`distance_falloff`, scoped rifles fire
/// without random spread over twice the range).
#[derive(Debug, Clone, Copy, PartialEq)]
struct BulletWeapon {
    damage: i32,
    spread: f32,
    falloff: bool,
    scoped: bool,
    range: f32,
}

const fn bullet(damage: i32, spread: f32, falloff: bool) -> BulletWeapon {
    BulletWeapon {
        damage,
        spread,
        falloff,
        scoped: false,
        range: BULLET_RANGE,
    }
}

/// [`BulletWeapon`] for a held weapon, or `None` for explosives, tools and non-weapons.
const fn bullet_weapon_params(weapon: i32) -> Option<BulletWeapon> {
    Some(match weapon {
        WP_KNIFE | WP_KNIFE_KABAR => BulletWeapon {
            range: KNIFE_RANGE,
            ..bullet(10, 0.0, false)
        },
        WP_LUGER
        | WP_COLT
        | WP_SILENCER
        | WP_SILENCED_COLT
        | WP_AKIMBO_COLT
        | WP_AKIMBO_LUGER
        | WP_AKIMBO_SILENCEDCOLT
        | WP_AKIMBO_SILENCEDLUGER => bullet(18, 600.0, true),
        WP_MP40 | WP_THOMPSON => bullet(18, 400.0, true),
        WP_STEN | WP_MP34 => bullet(14, 200.0, true),
        WP_FG42 => bullet(16, 500.0, true),
        WP_KAR98 | WP_CARBINE | WP_GARAND | WP_K43 => bullet(34, 250.0, false),
        WP_MOBILE_MG42 | WP_MOBILE_BROWNING => bullet(18, 2500.0, false),
        // `MOBILE_MG42_SPREAD * 0.05f` on the bipod.
        WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING_SET => bullet(18, 125.0, false),
        WP_GARAND_SCOPE | WP_K43_SCOPE => BulletWeapon {
            scoped: true,
            range: BULLET_RANGE * 2.0,
            ..bullet(50, 700.0, false)
        },
        WP_FG42_SCOPE => BulletWeapon {
            scoped: true,
            range: BULLET_RANGE * 2.0,
            ..bullet(30, 200.0, false)
        },
        _ => return None,
    })
}

/// Hitscan shot resolved by [`NativeVehicleGameHost::apply_hitscan_shot`].
#[derive(Debug, Clone, Copy, PartialEq)]
struct HitscanShot {
    damage: i32,
    range: f32,
    /// `Bullet_Fire_Extended` `distance_falloff`: 100% up to 1500 units, 50% from 2500.
    falloff: bool,
    /// `G_Damage` head shots: double damage, at least 50.
    headshot_bonus: bool,
    /// Kill-feed cause (the head-shot flag is filled in on a head hit).
    cause: DamageCause,
}

impl HitscanShot {
    /// The shot of a bullet / melee `weapon` with its table parameters.
    const fn for_bullet_weapon(weapon: i32, bw: BulletWeapon) -> Self {
        Self {
            damage: bw.damage,
            range: bw.range,
            falloff: bw.falloff,
            headshot_bonus: true,
            cause: DamageCause::new(bullet_means_of_death(weapon), weapon),
        }
    }
}

/// Damage a [`HitscanShot`] deals to a player hit `distance` units away.
fn hitscan_player_damage(shot: HitscanShot, distance: f32, headshot: bool) -> i32 {
    let mut damage = shot.damage;
    if shot.falloff {
        let d2 = distance * distance;
        let scale = (1.0 - (d2 - 1500.0 * 1500.0) / (2500.0 * 2500.0 - 1500.0 * 1500.0) * 0.5)
            .clamp(0.5, 1.0);
        damage = (damage as f32 * scale) as i32;
    }
    if headshot && shot.headshot_bonus {
        damage = if damage * 2 < 50 { 50 } else { damage * 2 };
    }
    damage
}

/// How long (ms) a killed player stays wounded before respawning: a medic can revive them during
/// this window, and tapping out (jump / `+activate` / `forcetapout`) skips the rest of it after
/// [`support::TAPOUT_RESPAWN_MS`] (#137).
const PLAYER_RESPAWN_DELAY_MS: i32 = 10_000;

/// Per-player server state tracked by [`NativeVehicleGameHost`].
#[derive(Debug, Clone)]
struct NativePlayer {
    pm_ps: PmovePlayerState,
    wire_ps: PlayerState,
    team: EntityTeam,
    player_class: i32,
    health: i32,
    ping_ms: i32,
    seat: Option<PlayerVehicleSeat>,
    prev_activate_down: bool,
    next_personal_fire_ms: i32,
    last_aim_angles: Vec3,
    last_raw_cmd_angles: [i32; 3],
    last_cmd_time: i32,
    last_team_switch_ms: Option<i32>,
    respawn_at_ms: i32,
    /// `TEAM_SPECTATOR`: free-flying, no body, no weapons (`team` is `Neutral`).
    spectator: bool,
    /// Set once the client picks a team / class itself; until then the auto-balanced team and
    /// default class are provisional and the first pick re-equips immediately.
    has_chosen_team: bool,
    /// `sess.latchPlayerType`: class given at the next spawn.
    latched_class: i32,
    /// `sess.latchPlayerWeapon` / `latchPlayerWeapon2` (internal numbering, `0` = default).
    primary_weapon: i32,
    secondary_weapon: i32,
    /// Level time of the last spawn (or in-place re-equip).
    spawn_time_ms: i32,
    /// A weapon was fired since the last spawn (closes the re-equip grace window).
    fired_since_spawn: bool,
    /// Entity event ring (`entityState_t.events[]` / `eventParms[]` / 8-bit `eventSequence`)
    /// fed from the playerstate's predictable events (`BG_PlayerStateToEntityState`), so other
    /// clients see this player fire, reload, switch and step.
    es_event_sequence: i32,
    es_events: [i32; MAX_PS_EVENTS],
    es_event_parms: [i32; MAX_PS_EVENTS],
    /// `CG_GetPlayerMaxHealth`: 100 + 10 per team medic (at most 125), medics x1.12 (#137).
    max_health: i32,
    /// Level time of the last death (`0` while alive), for the tap-out window.
    died_at_ms: i32,
}

impl NativePlayer {
    fn new(
        pm_ps: PmovePlayerState,
        wire_ps: PlayerState,
        team: EntityTeam,
        now: i32,
        aim: Vec3,
    ) -> Self {
        Self {
            pm_ps,
            wire_ps,
            team,
            player_class: PC_SOLDIER,
            health: 100,
            ping_ms: 0,
            seat: None,
            prev_activate_down: false,
            next_personal_fire_ms: now,
            last_aim_angles: aim,
            last_raw_cmd_angles: [0; 3],
            last_cmd_time: now,
            last_team_switch_ms: None,
            respawn_at_ms: 0,
            spectator: false,
            has_chosen_team: false,
            latched_class: PC_SOLDIER,
            primary_weapon: 0,
            secondary_weapon: 0,
            spawn_time_ms: now,
            fired_since_spawn: false,
            es_event_sequence: 0,
            es_events: [0; MAX_PS_EVENTS],
            es_event_parms: [0; MAX_PS_EVENTS],
            max_health: 100,
            died_at_ms: 0,
        }
    }

    /// Wire `team_t` ([`TEAM_SPECTATOR`] for spectators).
    const fn wire_team(&self) -> i32 {
        if self.spectator {
            TEAM_SPECTATOR
        } else {
            team_to_wire(self.team)
        }
    }

    /// `true` while a class / weapon pick still re-equips in place: the auto-assigned loadout
    /// was never confirmed, or the player spawned moments ago and has not fired yet.
    const fn can_reequip_in_place(&self, now: i32) -> bool {
        !self.spectator
            && self.health > 0
            && self.seat.is_none()
            && (!self.has_chosen_team
                || (!self.fired_since_spawn
                    && now.saturating_sub(self.spawn_time_ms) <= SPAWN_LOADOUT_GRACE_MS))
    }

    /// Append one event to the entity event ring.
    fn push_entity_event(&mut self, event: i32, parm: i32) {
        let slot = (self.es_event_sequence as usize) & (MAX_PS_EVENTS - 1);
        self.es_events[slot] = event;
        self.es_event_parms[slot] = parm;
        self.es_event_sequence = (self.es_event_sequence + 1) & 0xff;
    }

    /// `SetWolfSpawnWeapons` with the latched class / weapons (`ClientSpawn`): equips the
    /// class loadout, bumps `PERS_SPAWN_COUNT` and publishes the result on the wire.
    fn apply_spawn_loadout(&mut self, now: i32) {
        let team = if self.team == EntityTeam::Allies {
            TEAM_ALLIES
        } else {
            TEAM_AXIS
        };
        let loadout = bg_classes::set_wolf_spawn_weapons(
            &mut self.pm_ps,
            team,
            self.latched_class,
            self.primary_weapon,
            self.secondary_weapon,
            &NATIVE_SKILLS,
        );
        self.player_class = loadout.class;
        self.latched_class = loadout.class;
        self.primary_weapon = loadout.primary;
        self.secondary_weapon = loadout.secondary;
        self.spawn_time_ms = now;
        self.fired_since_spawn = false;
        self.pm_ps.persistant[PERS_TEAM] = self.wire_team();
        self.pm_ps.stats[STAT_HEALTH] = self.health;
        self.pm_ps.persistant[PERS_SPAWN_COUNT] =
            self.pm_ps.persistant[PERS_SPAWN_COUNT].wrapping_add(1) & 0x7fff;
        self.wire_ps.persistant[PERS_SPAWN_COUNT] =
            clamp_i16(self.pm_ps.persistant[PERS_SPAWN_COUNT]);
        sync_pmove_weapon_state(&self.pm_ps, &mut self.wire_ps, self.health);
    }

    /// Reset body / movement state for a fresh spawn at `origin` facing `angles`, then equip the
    /// latched loadout (`ClientSpawn`). The caller has already left any vehicle seat.
    fn spawn_at(
        &mut self,
        origin: Vec3,
        angles: Vec3,
        delta_wire: [i32; 3],
        delta_deg: Vec3,
        now: i32,
    ) {
        self.spectator = false;
        self.health = 100;
        self.respawn_at_ms = 0;
        self.seat = None;
        self.pm_ps.pm_type = PmType::Normal;
        self.pm_ps.pm_flags = PmFlags::empty();
        self.pm_ps.pm_time = 0;
        self.pm_ps.eflags = EntityFlags::empty();
        self.pm_ps.origin = origin;
        self.pm_ps.velocity = Vec3::ZERO;
        self.pm_ps.view_angles = angles;
        self.pm_ps.delta_angles = delta_deg;
        self.wire_ps.pm_type = PmType::Normal as i32;
        self.wire_ps.pm_flags = 0;
        self.wire_ps.pm_time = 0;
        self.wire_ps.e_flags = 0;
        self.wire_ps.origin = origin;
        self.wire_ps.velocity = Vec3::ZERO;
        self.wire_ps.viewangles = angles;
        self.wire_ps.delta_angles = delta_wire;
        self.wire_ps.team_num = team_to_wire(self.team);
        self.wire_ps.persistant[PERS_TEAM] = team_to_wire(self.team) as i16;
        self.last_aim_angles = angles;
        encode_player_vehicle_seat(&mut self.wire_ps, None);
        self.apply_spawn_loadout(now);
    }

    /// Become a spectator (`SetTeam(.., TEAM_SPECTATOR)`): no body, no weapons, free flight
    /// from the current view. The caller has already left any vehicle seat.
    fn become_spectator(&mut self) {
        self.spectator = true;
        self.team = EntityTeam::Neutral;
        self.health = 0;
        self.respawn_at_ms = 0;
        self.seat = None;
        self.pm_ps.pm_type = PmType::Spectator;
        self.pm_ps.pm_flags = PmFlags::empty();
        self.pm_ps.eflags = EntityFlags::empty();
        self.pm_ps.velocity = Vec3::ZERO;
        self.pm_ps.weapons = [0; 2];
        self.pm_ps.weapon = 0;
        self.pm_ps.ammo.fill(0);
        self.pm_ps.ammoclip.fill(0);
        self.pm_ps.persistant[PERS_TEAM] = TEAM_SPECTATOR;
        self.wire_ps.pm_type = PmType::Spectator as i32;
        self.wire_ps.pm_flags = 0;
        self.wire_ps.e_flags = 0;
        self.wire_ps.velocity = Vec3::ZERO;
        self.wire_ps.team_num = TEAM_SPECTATOR;
        self.wire_ps.persistant[PERS_TEAM] = TEAM_SPECTATOR as i16;
        encode_player_vehicle_seat(&mut self.wire_ps, None);
        // Spectators keep a nominal full health on the wire (`ClientSpawn`); `health == 0`
        // only keeps them out of every damage / spawn-pad / resupply check here.
        sync_pmove_weapon_state(&self.pm_ps, &mut self.wire_ps, 100);
    }
}

/// `Cmd_Team_f` weapon latching for `p` picking `class` on `team`: explicit picks win; without
/// one, a class change takes the class default primary / best secondary, otherwise the previous
/// picks are kept (through their other-team equivalents, e.g. Panzerfaust <-> Bazooka) when the
/// class still has them.
fn latched_weapons(
    p: &NativePlayer,
    team: EntityTeam,
    class: i32,
    weapon1: i32,
    weapon2: i32,
) -> (i32, i32) {
    let team_id = if team == EntityTeam::Allies {
        TEAM_ALLIES
    } else {
        TEAM_AXIS
    };
    let def = bg_classes::player_class_def(team_id, class);
    let class_change = class != p.player_class || class != p.latched_class;
    let fit = |list: &[bg_classes::ClassWeapon], weapon: i32| -> i32 {
        let has = |w: i32| w != 0 && list.iter().any(|c| c.weapon == w);
        let equivalent = bg_classes::team_equivalent_weapon(weapon);
        if has(weapon) {
            weapon
        } else if has(equivalent) {
            equivalent
        } else {
            0
        }
    };
    let mut primary = weapon1;
    if primary == 0 && !class_change {
        primary = fit(def.primary, p.primary_weapon);
    }
    if primary == 0 {
        primary = def.primary[0].weapon;
    }
    let mut secondary = weapon2;
    if secondary == 0 && !class_change {
        secondary = fit(def.secondary, p.secondary_weapon);
    }
    if secondary == 0 {
        secondary = bg_classes::best_secondary_weapon(team_id, class, primary, &NATIVE_SKILLS);
    }
    (primary, secondary)
}

#[inline]
fn aabb_overlaps(a_mins: Vec3, a_maxs: Vec3, b_mins: Vec3, b_maxs: Vec3) -> bool {
    a_mins.x <= b_maxs.x
        && a_maxs.x >= b_mins.x
        && a_mins.y <= b_maxs.y
        && a_maxs.y >= b_mins.y
        && a_mins.z <= b_maxs.z
        && a_maxs.z >= b_mins.z
}

/// Ray-AABB slab intersection returning entry distance along `origin + dir * t` in `[0, max_dist]`.
fn ray_aabb_distance(
    origin: Vec3,
    dir: Vec3,
    mins: Vec3,
    maxs: Vec3,
    max_dist: f32,
) -> Option<f32> {
    let mut tmin = 0.0_f32;
    let mut tmax = max_dist;
    for axis in 0..3 {
        let o = origin[axis];
        let d = dir[axis];
        let bmin = mins[axis];
        let bmax = maxs[axis];
        if d.abs() < 1e-6 {
            if o < bmin || o > bmax {
                return None;
            }
        } else {
            let inv_d = 1.0 / d;
            let mut t1 = (bmin - o) * inv_d;
            let mut t2 = (bmax - o) * inv_d;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }
    Some(tmin)
}

fn clamp_relative_yaw_deg(
    base_yaw: f32,
    world_yaw: f32,
    yaw_min: Option<f32>,
    yaw_max: Option<f32>,
) -> f32 {
    if yaw_min.is_none() && yaw_max.is_none() {
        return world_yaw;
    }
    let rel = shortest_deg_delta(base_yaw, world_yaw);
    let min = yaw_min.unwrap_or(-180.0);
    let max = yaw_max.unwrap_or(180.0);
    normalize_deg_360(base_yaw + rel.clamp(min, max))
}

/// Independently slew a vehicle's mounted top MG toward `target_aim` so the gunner seat never
/// freezes when seat 0 (Driver) is occupied, idle, or lagging (#73, #168).
fn step_top_mg_aim(vehicle: &mut ServerVehicle, seat_index: u8, target_aim: Vec3, dt_secs: f32) {
    if vehicle.is_destroyed() || dt_secs <= 0.0 || vehicle.spec.top_mg_damage <= 0 {
        return;
    }
    let max_mg_slew = vehicle.spec.top_mg_slew_deg_per_sec * dt_secs;
    let mg_base_yaw = if vehicle.spec.turret_slew_deg_per_sec > 0.0 {
        vehicle.move_state.turret_yaw
    } else {
        vehicle.move_state.hull_angles.y
    };
    let seat = vehicle.spec.seats.get(usize::from(seat_index)).or_else(|| {
        vehicle
            .spec
            .seats
            .iter()
            .find(|s| s.role == SeatRole::Gunner)
    });
    vehicle.move_state.top_mg_yaw =
        approach_angle_deg(vehicle.move_state.top_mg_yaw, target_aim.y, max_mg_slew);
    if let Some(seat) = seat {
        vehicle.move_state.top_mg_yaw = clamp_relative_yaw_deg(
            mg_base_yaw,
            vehicle.move_state.top_mg_yaw,
            seat.yaw_min_deg,
            seat.yaw_max_deg,
        );
        let target_pitch = target_aim.x.clamp(seat.pitch_min_deg, seat.pitch_max_deg);
        let delta =
            (target_pitch - vehicle.move_state.top_mg_pitch).clamp(-max_mg_slew, max_mg_slew);
        vehicle.move_state.top_mg_pitch =
            (vehicle.move_state.top_mg_pitch + delta).clamp(seat.pitch_min_deg, seat.pitch_max_deg);
    }
}

/// Last-resort exit position when `find_clear_exit_origin_with_spec` found no validated side, ring
/// or roof spot (#73, #87): stand on the hull roof above the seat, which is always outside the
/// vehicle's oriented hull (a `+96 Z` spot above the origin is inside the turret / truck body).
///
/// Only when a ceiling also blocks the roof does the player stay at the seat: oriented hull
/// traces let a player inside a hull slide out of it (never deeper), whereas a player embedded
/// in world geometry would be stuck for good.
fn ceiling_checked_exit_fallback(
    vehicle: &ServerVehicle,
    seat_index: u8,
    world: &dyn CollisionWorld,
) -> Vec3 {
    let world_clear = |spot: Vec3| {
        let tr = world.trace_world_and_entities(
            spot,
            spot,
            STAND_MINS,
            STAND_MAXS,
            vehicle.entity_num,
            MASK_PLAYERSOLID,
            true,
        );
        !tr.start_solid && !tr.all_solid
    };
    let roof = vehicle_roof_exit_origin_with_spec(&vehicle.move_state, &vehicle.spec, seat_index);
    if world_clear(roof) {
        return roof;
    }
    let seat =
        vehicle_seat_world_transform_with_spec(&vehicle.move_state, &vehicle.spec, seat_index)
            .map(|pose| pose.origin)
            .filter(|origin| origin.is_finite() && world_clear(*origin));
    tracing::warn!(
        vehicle = vehicle.entity_num,
        seat = seat_index,
        at_seat = seat.is_some(),
        "no clear vehicle exit spot; crew left on the hull roof or at the seat"
    );
    seat.unwrap_or(roof)
}

/// Settle a freshly spawned or respawned vehicle down onto solid ground so it does not hover
/// above its spawn pad.
fn settle_vehicle_on_ground(vehicle: &mut ServerVehicle, world: &dyn CollisionWorld) {
    let start = vehicle.move_state.origin + Vec3::new(0.0, 0.0, 16.0);
    let end = vehicle.move_state.origin - Vec3::new(0.0, 0.0, 256.0);
    let tr = world.trace_world_and_entities(
        start,
        end,
        vehicle.spec.hull_mins,
        vehicle.spec.hull_maxs,
        vehicle.entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    if tr.fraction < 1.0 && !tr.all_solid && !tr.start_solid {
        vehicle.move_state.origin = tr.end_pos;
        vehicle.move_state.grounded = true;
        if tr.plane_normal.z > 0.5 {
            vehicle.move_state.ground_normal = tr.plane_normal.normalize_or_zero();
        }
    }
}

/// Compute `delta_angles` shorts so `cmd_angles + delta_angles == target_angles`
/// (`SetClientViewAngle`).
fn compute_delta_angles(target_deg: Vec3, raw_cmd_angles: [i32; 3]) -> ([i32; 3], Vec3) {
    let target_shorts = [
        i32::from(angle2short(target_deg.x)),
        i32::from(angle2short(target_deg.y)),
        i32::from(angle2short(target_deg.z)),
    ];
    let delta_wire = [
        i32::from((target_shorts[0].wrapping_sub(raw_cmd_angles[0])) as i16),
        i32::from((target_shorts[1].wrapping_sub(raw_cmd_angles[1])) as i16),
        i32::from((target_shorts[2].wrapping_sub(raw_cmd_angles[2])) as i16),
    ];
    let delta_deg = Vec3::new(
        short2angle(delta_wire[0] as i16),
        short2angle(delta_wire[1] as i16),
        short2angle(delta_wire[2] as i16),
    );
    (delta_wire, delta_deg)
}

struct CollisionWorldPmoveAdapter<'a>(&'a dyn CollisionWorld);

impl PmoveWorld for CollisionWorldPmoveAdapter<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.0
            .trace_world_and_entities(start, end, mins, maxs, ENTITYNUM_NONE, content_mask, true)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.0
            .point_contents_world_and_entities(point, ENTITYNUM_NONE)
    }
}

/// Pure-Rust Native game host with multi-crew drivable vehicles and Tank Arena support
/// (issue #58 / plan §7b).
///
/// Implements [`GameHost`] so [`crate::DedicatedServer`] can run Tank Arena (and any `.egw` map
/// with `vehicle_spawn` entities) end-to-end with both human clients and the load-test swarm.
#[derive(Debug)]
pub struct NativeVehicleGameHost {
    players: HashMap<i32, NativePlayer>,
    vehicles: Vec<ServerVehicle>,
    vehicle_defs: LoadedVehicleDefs,
    player_spawns: Vec<PlayerSpawnDef>,
    preferred_spawns: HashMap<i32, (Vec3, f32, bool)>,
    supplied_clients: HashMap<i32, bool>,
    territory_sync_scratch: Vec<(i32, TerritoryClientSync)>,
    pending_territory_events: Vec<String>,
    pmove_config: PmoveConfig,
    vmove_config: VmoveConfig,
    last_frame_time: i32,
    sound_events: Vec<VehicleSoundEvent>,
    combat_events: Vec<HostCombatEvent>,
    votes: CallVoteManager,
    /// `crandom()` state for infantry bullet spread (xorshift32, never zero).
    rng_state: u32,
    /// Random bullet spread (`Bullet_Endpos`); tests turn it off for exact rays.
    bullet_spread: bool,
    /// Live missiles, charges, packs, temp events and queued strikes (#137).
    ordnance: OrdnanceState,
    /// Spawn protection length (`g_spawnInvul`, ms; `0` disables it).
    spawn_shield_ms: i32,
    /// Next once-a-second regeneration / max-health tick.
    next_regen_ms: i32,
    /// `egw_objective` / cabinet state (S2).
    objectives: crate::objectives::MapObjectives,
    /// Host-side objective bookkeeping (linked colliders, cabinet / gate / radar timers) (S2).
    objective_host: objective_hooks::ObjectiveHostState,
    /// Territory-driven `vehicle_spawn` pad gating (S1).
    vehicle_pads: VehiclePadSync,
    /// `misc_mg42` emplacements (S3).
    mg42: mg42::Mg42State,
}

/// `g_spawnInvul`: spawn protection after (re)spawning, broken by firing.
const SPAWN_SHIELD_MS: i32 = 3_000;

/// `CS_CHARGETIMES` (ET:Legacy configstring 38).
const CS_CHARGETIMES: u16 = 38;

/// ET:Legacy default class charge times (`g_soldierChargeTime`, `g_medicChargeTime`,
/// `g_engineerChargeTime`, `g_LTChargeTime`, `g_covertopsChargeTime`). The server's pmove and
/// the clients' prediction (via [`CS_CHARGETIMES`]) gate packs, explosives and fire support on
/// the same charge bar.
const NATIVE_CHARGE_TIMES: ChargeTimes = ChargeTimes {
    soldier: 20_000,
    medic: 45_000,
    engineer: 30_000,
    fieldops: 40_000,
    covertops: 30_000,
};

/// `CS_CHARGETIMES` value (`x0..x4` Axis, `a0..a4` Allies) for [`NATIVE_CHARGE_TIMES`].
fn charge_times_configstring() -> String {
    let t = NATIVE_CHARGE_TIMES;
    let mut out = String::new();
    for team in ['x', 'a'] {
        for (idx, ms) in [t.soldier, t.medic, t.engineer, t.fieldops, t.covertops]
            .into_iter()
            .enumerate()
        {
            out.push_str(&format!("\\{team}{idx}\\{ms}"));
        }
    }
    out
}

impl Default for NativeVehicleGameHost {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeVehicleGameHost {
    /// Construct a new [`NativeVehicleGameHost`] configured with Native forced `pmove_fixed 1` /
    /// `pmove_msec 8`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            players: HashMap::new(),
            vehicles: Vec::new(),
            vehicle_defs: LoadedVehicleDefs::with_builtins(),
            player_spawns: Vec::new(),
            preferred_spawns: HashMap::new(),
            supplied_clients: HashMap::new(),
            territory_sync_scratch: Vec::new(),
            pending_territory_events: Vec::new(),
            pmove_config: PmoveConfig {
                charge_times: NATIVE_CHARGE_TIMES,
                ..native_pmove_config()
            },
            vmove_config: VmoveConfig::default(),
            last_frame_time: 0,
            sound_events: Vec::new(),
            combat_events: Vec::new(),
            votes: CallVoteManager::default(),
            rng_state: 0x9e37_79b9,
            bullet_spread: true,
            ordnance: OrdnanceState::default(),
            spawn_shield_ms: SPAWN_SHIELD_MS,
            next_regen_ms: 0,
            objectives: crate::objectives::MapObjectives::default(),
            objective_host: objective_hooks::ObjectiveHostState::default(),
            vehicle_pads: VehiclePadSync::default(),
            mg42: mg42::Mg42State::default(),
        }
    }

    /// Borrow the map objective state (`egw_objective`, cabinets).
    #[must_use]
    pub fn objectives(&self) -> &crate::objectives::MapObjectives {
        &self.objectives
    }

    /// `crandom()`: uniform in `[-1, 1)`.
    fn crandom(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
    }

    /// Borrow all live server vehicles.
    #[must_use]
    pub fn vehicles(&self) -> &[ServerVehicle] {
        &self.vehicles
    }

    /// Borrow the active [`VehicleDefRegistry`] loaded for the current map (#168).
    #[must_use]
    pub fn vehicle_defs(&self) -> &VehicleDefRegistry {
        &self.vehicle_defs.registry
    }

    /// Resolve a vehicle slot index in `O(1)` time from `entity_num - VEHICLE_ENTITY_BASE` (#79).
    #[inline]
    fn vehicle_index(&self, entity_num: i32) -> Option<usize> {
        let idx = usize::try_from(entity_num.checked_sub(VEHICLE_ENTITY_BASE)?).ok()?;
        self.vehicles
            .get(idx)
            .filter(|v| v.entity_num == entity_num)
            .map(|_| idx)
    }

    /// Look up a vehicle by entity number in `O(1)` time.
    #[must_use]
    pub fn vehicle_by_entity(&self, entity_num: i32) -> Option<&ServerVehicle> {
        let idx = self.vehicle_index(entity_num)?;
        self.vehicles.get(idx)
    }

    #[inline]
    fn vehicle_by_entity_mut(&mut self, entity_num: i32) -> Option<&mut ServerVehicle> {
        let idx = self.vehicle_index(entity_num)?;
        self.vehicles.get_mut(idx)
    }

    /// Return a player's active vehicle seat binding, if seated.
    #[must_use]
    pub fn player_seat(&self, client_num: i32) -> Option<PlayerVehicleSeat> {
        self.players.get(&client_num).and_then(|p| p.seat)
    }

    /// Return a player's current health.
    #[must_use]
    pub fn player_health(&self, client_num: i32) -> Option<i32> {
        self.players.get(&client_num).map(|p| p.health)
    }

    /// Set a player's W:ET class (`PC_SOLDIER = 0`, `PC_ENGINEER = 2`, etc.; out-of-range values
    /// are soldiers) immediately and re-equip that class's loadout in place. Server-side hook:
    /// clients pick theirs with the `team` / `class` commands, which latch until the next spawn.
    pub fn set_player_class(&mut self, client_num: i32, player_class: i32) {
        let now = self.last_frame_time;
        if let Some(p) = self.players.get_mut(&client_num)
            && !p.spectator
        {
            p.latched_class = bg_classes::sanitize_class(player_class);
            p.apply_spawn_loadout(now);
        }
    }

    /// The player's current class (`stats[STAT_PLAYER_CLASS]`).
    #[must_use]
    pub fn player_class(&self, client_num: i32) -> Option<i32> {
        self.players.get(&client_num).map(|p| p.player_class)
    }

    /// Override `client_num`'s preferred respawn origin (from territory, forward, or rally spawn
    /// selection, #53). Passing `None` restores default map spawn selection.
    pub fn set_preferred_spawn_origin(&mut self, client_num: i32, origin: Option<Vec3>) {
        match origin {
            Some(pos) => {
                let yaw = self
                    .preferred_spawns
                    .get(&client_num)
                    .map_or(0.0, |&(_, y, _)| y);
                self.preferred_spawns.insert(client_num, (pos, yaw, false));
            }
            None => {
                self.preferred_spawns.remove(&client_num);
            }
        }
    }

    /// Override `client_num`'s preferred respawn `(origin, yaw_deg)` and mark whether it targets
    /// a squad rally point (whose charge is consumed on respawn, #53).
    pub fn set_preferred_spawn(
        &mut self,
        client_num: i32,
        spawn: Option<(Vec3, f32)>,
        is_rally: bool,
    ) {
        match spawn {
            Some((pos, yaw)) => {
                self.preferred_spawns
                    .insert(client_num, (pos, yaw, is_rally));
            }
            None => {
                self.preferred_spawns.remove(&client_num);
            }
        }
    }

    /// Set whether `client_num` is currently inside an HQ-supplied region (#53).
    ///
    /// Players in cut-off regions (`supplied == false`) cannot resupply ammo or health until
    /// reconnected to HQ.
    pub fn set_client_supplied(&mut self, client_num: i32, supplied: bool) {
        self.supplied_clients.insert(client_num, supplied);
    }

    /// Return whether `client_num` is currently marked as HQ-supplied (defaults to `true`).
    #[must_use]
    pub fn client_supplied(&self, client_num: i32) -> bool {
        self.supplied_clients
            .get(&client_num)
            .copied()
            .unwrap_or(true)
    }

    /// Attempt to resupply `client_num`'s health and reserve ammo.
    ///
    /// Returns `false` when the player is absent, dead, or inside a cut-off territory region
    /// (`!supplied`).
    pub fn resupply_player(&mut self, client_num: i32, health_gain: i32, ammo_gain: i32) -> bool {
        if !self.client_supplied(client_num) {
            return false;
        }
        let Some(p) = self.players.get_mut(&client_num) else {
            return false;
        };
        if p.health <= 0 {
            return false;
        }
        if health_gain > 0 {
            p.health = (p.health + health_gain).min(p.max_health.max(p.health));
            p.pm_ps.stats[STAT_HEALTH] = p.health;
            p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
        }
        if ammo_gain > 0 {
            // Reserve ammo for the held weapon (the primary while holding a tool), capped at the
            // weapon's `maxAmmo`.
            let weapon = if weapon_entry(p.pm_ps.weapon).use_ammo {
                p.pm_ps.weapon
            } else {
                p.primary_weapon
            };
            let wd = weapon_entry(weapon);
            if wd.use_ammo {
                let slot = weapon_slot(wd.ammo_index);
                let cur = p.pm_ps.ammo[slot];
                let next = cur.saturating_add(ammo_gain).min(wd.max_ammo.max(cur));
                p.pm_ps.ammo[slot] = next;
                p.wire_ps.ammo[slot] = clamp_i16(next);
            }
        }
        true
    }

    fn apply_territory_client_sync(&mut self, client_num: i32, sync: TerritoryClientSync) {
        self.set_client_supplied(client_num, sync.supplied);
        if let Some((origin, yaw_deg, is_rally)) = sync.preferred_spawn
            && origin.x.is_finite()
            && origin.y.is_finite()
            && origin.z.is_finite()
            && yaw_deg.is_finite()
        {
            self.set_preferred_spawn(client_num, Some((origin, yaw_deg)), is_rally);
        } else {
            self.set_preferred_spawn(client_num, None, false);
        }
    }

    fn sync_territory_client_from_bridge(
        &mut self,
        client_num: i32,
        engine: &dyn GameEngineBridge,
    ) {
        if let Some(sync) = engine.territory_client_sync(client_num) {
            self.apply_territory_client_sync(client_num, sync);
            return;
        }
        let Some(encoded) =
            engine.vm_ext_get_value(&format!("{TERRITORY_CLIENT_SYNC_PREFIX}{client_num}"))
        else {
            return;
        };
        let mut parts = encoded.split('|');
        let supplied = parts.next().is_some_and(|v| v != "0");
        let has_spawn = parts.next().is_some_and(|v| v == "1");
        let is_rally = parts.next().is_some_and(|v| v == "1");
        let preferred_spawn = if has_spawn
            && let (Some(x), Some(y), Some(z), Some(yaw)) = (
                parts.next().and_then(|s| s.parse::<f32>().ok()),
                parts.next().and_then(|s| s.parse::<f32>().ok()),
                parts.next().and_then(|s| s.parse::<f32>().ok()),
                parts.next().and_then(|s| s.parse::<f32>().ok()),
            ) {
            Some((Vec3::new(x, y, z), yaw, is_rally))
        } else {
            None
        };
        self.apply_territory_client_sync(
            client_num,
            TerritoryClientSync {
                supplied,
                preferred_spawn,
            },
        );
    }

    fn sync_all_territory_clients_from_bridge(&mut self, engine: &mut dyn GameEngineBridge) {
        let mut dirty = std::mem::take(&mut self.territory_sync_scratch);
        let supported = engine.take_dirty_territory_client_syncs(&mut dirty);
        if supported {
            for &(cid, sync) in &dirty {
                if self.players.contains_key(&cid) {
                    self.apply_territory_client_sync(cid, sync);
                }
            }
            dirty.clear();
            self.territory_sync_scratch = dirty;
            return;
        }
        dirty.clear();
        self.territory_sync_scratch = dirty;
        let cids: Vec<i32> = self.players.keys().copied().collect();
        for cid in cids {
            self.sync_territory_client_from_bridge(cid, engine);
        }
    }

    fn flush_territory_events(&mut self, engine: &mut dyn GameEngineBridge) {
        for event in self.pending_territory_events.drain(..) {
            engine.cvar_set_description(TERRITORY_HOST_EVENT_KEY, &event);
        }
        // Ordnance / class-ability prints (`cp` / `cpm`) queued while the world was borrowed.
        for (client, text) in self.ordnance.server_commands.drain(..) {
            engine.send_server_command(client, &text);
        }
    }

    fn push_combat_event(&mut self, event: HostCombatEvent) {
        if self.combat_events.len() < MAX_PENDING_COMBAT_EVENTS {
            self.combat_events.push(event);
        }
    }

    /// Compute the shooter's lag-compensated antilag target timestamp, clamped to
    /// `0..=MAX_ANTILAG_REWIND_MS`, returning `(rewind_ms, target_time_ms)` (#73).
    fn shooter_antilag_target(&self, shooter_client: i32, now_ms: i32) -> (i32, i32) {
        let Some(player) = self.players.get(&shooter_client) else {
            return (0, now_ms);
        };
        let raw_rewind = if player.ping_ms > 0 {
            player.ping_ms
        } else {
            now_ms.saturating_sub(player.last_cmd_time).max(0)
        };
        let rewind_ms = clamp_antilag_rewind_ms(raw_rewind);
        (rewind_ms, now_ms.saturating_sub(rewind_ms))
    }

    /// Returns `true` when `vehicle_idx` belongs to `shooter_team` (either via team lock or
    /// active crew on a neutral vehicle) so friendly fire is prevented (#73).
    fn is_friendly_vehicle(&self, vehicle_idx: usize, shooter_team: EntityTeam) -> bool {
        if shooter_team == EntityTeam::Neutral {
            return false;
        }
        let Some(v) = self.vehicles.get(vehicle_idx) else {
            return false;
        };
        if v.team != EntityTeam::Neutral {
            return v.team == shooter_team;
        }
        v.occupants
            .iter()
            .take(v.seat_count())
            .flatten()
            .any(|cid| {
                self.players
                    .get(cid)
                    .is_some_and(|p| p.team == shooter_team)
            })
    }

    /// Returns `true` if no living player or other vehicle overlaps `vehicle_idx`'s respawn pad
    /// volume (#73).
    fn is_vehicle_spawn_pad_clear(&self, vehicle_idx: usize, level_time: i32) -> bool {
        let Some(v) = self.vehicles.get(vehicle_idx) else {
            return false;
        };
        let prospective = VehicleMoveState::spawn(
            v.spawn.vehicle_type,
            v.spawn.origin,
            v.spawn.yaw_deg,
            level_time,
        );
        let (raw_mins, raw_maxs) = vehicle_world_bounds_with_spec(&prospective, &v.spec);
        let pad_mins = raw_mins - Vec3::new(4.0, 4.0, 24.0);
        let pad_maxs = raw_maxs + Vec3::new(4.0, 4.0, 4.0);

        for player in self.players.values() {
            if player.health <= 0 {
                continue;
            }
            let p_mins = player.wire_ps.origin + STAND_MINS;
            let p_maxs = player.wire_ps.origin + STAND_MAXS;
            if aabb_overlaps(pad_mins, pad_maxs, p_mins, p_maxs) {
                return false;
            }
        }

        for (other_idx, other) in self.vehicles.iter().enumerate() {
            if other_idx == vehicle_idx || other.dormant {
                continue;
            }
            let (o_mins, o_maxs) = vehicle_world_bounds_with_spec(&other.move_state, &other.spec);
            if aabb_overlaps(pad_mins, pad_maxs, o_mins, o_maxs) {
                return false;
            }
        }
        true
    }

    /// Return sound cues emitted during the most recent frame (for spatial/LOS audio routing).
    #[must_use]
    pub fn last_sound_events(&self) -> &[VehicleSoundEvent] {
        &self.sound_events
    }

    /// Build [`TrackedEntity`] records for every active player and vehicle, including
    /// `vehicle_exposed_occupants` for [`crate::interest::select_entities_for_observer`].
    #[must_use]
    pub fn tracked_entities(&self, level_time: i32) -> Vec<TrackedEntity> {
        let player_teams: HashMap<i32, EntityTeam> =
            self.players.iter().map(|(&c, p)| (c, p.team)).collect();
        let mut out = Vec::with_capacity(self.players.len() + self.vehicles.len());

        for (&client_num, player) in &self.players {
            if player.spectator {
                continue;
            }
            let es = self.player_entity_state(client_num, player);
            out.push(TrackedEntity::new(
                es,
                player.team,
                true,
                STAND_MINS,
                STAND_MAXS,
            ));
        }

        for vehicle in self.vehicles.iter().filter(|v| v.is_present()) {
            let es = vehicle.to_entity_state(level_time);
            let team = vehicle.effective_team(&player_teams);
            let tracked = TrackedEntity::new(
                es,
                team,
                false,
                vehicle.spec.hull_mins,
                vehicle.spec.hull_maxs,
            )
            .with_vehicle(vehicle.exposed_occupants());
            out.push(tracked);
        }

        // Missiles, charges, packs, airstrike planes and temp events (#137): never LOS-hidden,
        // distance-culled (and `SVF_SINGLECLIENT`-filtered for caller-only HQ messages).
        for (es, team, single_client) in self.ordnance_entities() {
            let mut tracked = TrackedEntity::new(
                es,
                team,
                false,
                ordnance::GRENADE_MINS,
                ordnance::GRENADE_MAXS,
            );
            if let Some(recipient) = single_client {
                tracked = tracked.with_single_client(recipient);
            }
            out.push(tracked);
        }
        // `misc_mg42` guns and tripods (S3).
        out.extend(self.mg42_tracked_entities());
        // Map objective models and solid-box colliders (S2).
        // Objective render models (non-zero `modelindex`) are broadcast so landmarks such as the
        // radar dish or a blown bridge read from anywhere; collider boxes stay distance-culled.
        out.extend(
            self.objective_entities()
                .into_iter()
                .map(|(es, mins, maxs)| {
                    let render = es.modelindex > 0;
                    let tracked = TrackedEntity::new(es, EntityTeam::Neutral, false, mins, maxs);
                    if render {
                        tracked.with_broadcast()
                    } else {
                        tracked
                    }
                }),
        );

        out.sort_by_key(|t| t.state.number);
        out
    }

    /// Attempt to board the nearest enterable vehicle whose oriented hull is within
    /// [`VEHICLE_ENTER_REACH`] of the player (or whose centre is within
    /// [`VEHICLE_ENTER_RADIUS`]) with unobstructed line of sight from the player's eyes to the
    /// hull (#73, #137).
    pub fn try_enter_nearest_vehicle(
        &mut self,
        client_num: i32,
        world: &dyn CollisionWorld,
    ) -> Option<PlayerVehicleSeat> {
        let (origin, viewheight, team, already_seated, alive) = {
            let p = self.players.get(&client_num)?;
            (
                p.pm_ps.origin,
                p.wire_ps.viewheight,
                p.team,
                p.seat.is_some(),
                p.health > 0,
            )
        };
        if already_seated || !alive {
            return None;
        }
        let player_eye = origin + Vec3::new(0.0, 0.0, viewheight as f32);

        let mut best: Option<(usize, f32, u8)> = None;
        for (idx, vehicle) in self.vehicles.iter().enumerate() {
            if !vehicle.can_team_enter(team) {
                continue;
            }
            let Some(surface) = hull_closest_point(vehicle, origin) else {
                continue;
            };
            let dist = surface.distance(origin);
            let centre_dist = vehicle.move_state.origin.distance(origin);
            if dist > VEHICLE_ENTER_REACH && centre_dist > VEHICLE_ENTER_RADIUS {
                continue;
            }
            let Some(seat_idx) = vehicle.first_free_seat() else {
                continue;
            };
            // Look at the hull point nearest the eyes (the player may stand on the roof).
            let eye_surface = hull_closest_point(vehicle, player_eye).unwrap_or(surface);
            if !hull_point_visible(world, player_eye, eye_surface, vehicle.entity_num) {
                continue;
            }
            if best.is_none_or(|(_, best_d, _)| dist < best_d) {
                best = Some((idx, dist, seat_idx));
            }
        }

        let (v_idx, _, seat_idx) = best?;
        let vehicle = &mut self.vehicles[v_idx];
        vehicle.occupants[usize::from(seat_idx)] = Some(client_num);
        if seat_idx == 0 {
            vehicle.last_driver = None;
        }
        let binding = PlayerVehicleSeat {
            vehicle_entity_num: vehicle.entity_num,
            seat_index: seat_idx,
        };
        let pose =
            vehicle_seat_world_transform_with_spec(&vehicle.move_state, &vehicle.spec, seat_idx);
        let is_gunner = vehicle
            .spec
            .seats
            .get(usize::from(seat_idx))
            .is_some_and(|s| s.role == SeatRole::Gunner);
        let top_mg_heat = if is_gunner {
            vehicle.top_mg_heat.round() as i32
        } else {
            0
        };
        let velocity = vehicle.move_state.velocity;

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = Some(binding);
            if let Some(pose) = pose {
                player.pm_ps.origin = pose.origin;
                player.pm_ps.velocity = velocity;
                player.wire_ps.origin = pose.origin;
                player.wire_ps.velocity = velocity;
            }
            player.wire_ps.cur_weap_heat = top_mg_heat;
            encode_player_vehicle_seat(&mut player.wire_ps, Some(binding));
        }

        Some(binding)
    }

    /// Disembark `client_num` from their current vehicle onto a clear, non-solid world position.
    pub fn exit_vehicle(&mut self, client_num: i32, world: &dyn CollisionWorld) -> bool {
        let Some(binding) = self.players.get(&client_num).and_then(|p| p.seat) else {
            return false;
        };
        let Some(v_idx) = self.vehicle_index(binding.vehicle_entity_num) else {
            if let Some(player) = self.players.get_mut(&client_num) {
                player.seat = None;
                player.wire_ps.cur_weap_heat = 0;
                encode_player_vehicle_seat(&mut player.wire_ps, None);
            }
            return false;
        };

        let last_frame_time = self.last_frame_time;
        let vehicle = &mut self.vehicles[v_idx];
        let exit_pos = find_clear_exit_origin_with_spec(
            &vehicle.move_state,
            &vehicle.spec,
            binding.seat_index,
            world,
            vehicle.entity_num,
        )
        .unwrap_or_else(|| ceiling_checked_exit_fallback(vehicle, binding.seat_index, world));

        if let Some(slot) = vehicle.occupants.get_mut(usize::from(binding.seat_index))
            && *slot == Some(client_num)
        {
            *slot = None;
        }
        if binding.seat_index == 0 {
            vehicle.last_driver = None;
            vehicle.move_state.command_time = last_frame_time;
        }

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = None;
            player.pm_ps.origin = exit_pos;
            player.pm_ps.velocity = Vec3::ZERO;
            player.wire_ps.origin = exit_pos;
            player.wire_ps.velocity = Vec3::ZERO;
            player.wire_ps.cur_weap_heat = 0;
            encode_player_vehicle_seat(&mut player.wire_ps, None);
        }
        true
    }

    /// Switch `client_num` to `requested_seat` (or next open seat when `None`) inside their current
    /// vehicle.
    pub fn switch_seat(&mut self, client_num: i32, requested_seat: Option<u8>) -> Option<u8> {
        let binding = self.players.get(&client_num)?.seat?;
        let last_frame_time = self.last_frame_time;
        let vehicle = self.vehicle_by_entity_mut(binding.vehicle_entity_num)?;
        if vehicle.is_destroyed() {
            return None;
        }
        let count = vehicle.seat_count();
        let target_seat = if let Some(req) = requested_seat {
            let idx = usize::from(req);
            if idx < count && vehicle.occupants[idx].is_none() {
                Some(req)
            } else {
                None
            }
        } else {
            (1..count).find_map(|offset| {
                let candidate = (usize::from(binding.seat_index) + offset) % count;
                vehicle.occupants[candidate]
                    .is_none()
                    .then_some(candidate as u8)
            })
        }?;

        vehicle.occupants[usize::from(binding.seat_index)] = None;
        vehicle.occupants[usize::from(target_seat)] = Some(client_num);
        if binding.seat_index == 0 {
            vehicle.last_driver = None;
            vehicle.move_state.command_time = last_frame_time;
        } else if target_seat == 0 {
            vehicle.last_driver = None;
        }
        let new_binding = PlayerVehicleSeat {
            vehicle_entity_num: vehicle.entity_num,
            seat_index: target_seat,
        };
        let pose =
            vehicle_seat_world_transform_with_spec(&vehicle.move_state, &vehicle.spec, target_seat);
        let is_gunner = vehicle
            .spec
            .seats
            .get(usize::from(target_seat))
            .is_some_and(|s| s.role == SeatRole::Gunner);
        let top_mg_heat = if is_gunner {
            vehicle.top_mg_heat.round() as i32
        } else {
            0
        };

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = Some(new_binding);
            if let Some(pose) = pose {
                player.pm_ps.origin = pose.origin;
                player.wire_ps.origin = pose.origin;
            }
            player.wire_ps.cur_weap_heat = top_mg_heat;
            encode_player_vehicle_seat(&mut player.wire_ps, Some(new_binding));
        }
        Some(target_seat)
    }

    /// Apply `damage` to vehicle `vehicle_entity_num`, ejecting occupants and scheduling respawn if
    /// destroyed.
    pub fn damage_vehicle(
        &mut self,
        vehicle_entity_num: i32,
        damage: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        self.damage_vehicle_by(
            ENTITYNUM_WORLD,
            vehicle_entity_num,
            damage,
            level_time,
            world,
        )
    }

    /// [`Self::damage_vehicle`] crediting `attacker` (a client slot, or `ENTITYNUM_WORLD`) with
    /// the wreck's casualties in the kill feed.
    fn damage_vehicle_by(
        &mut self,
        attacker: i32,
        vehicle_entity_num: i32,
        damage: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        if damage <= 0 {
            return false;
        }
        let Some(v_idx) = self.vehicle_index(vehicle_entity_num) else {
            return false;
        };
        if self.vehicles[v_idx].is_destroyed() {
            return false;
        }
        self.vehicles[v_idx].health = (self.vehicles[v_idx].health - damage).max(0);
        if self.vehicles[v_idx].health > 0 {
            return false;
        }

        // Vehicle destroyed -> enter wreck state, eject all occupants, schedule respawn.
        self.vehicles[v_idx].move_state.destroyed = true;
        self.vehicles[v_idx].last_driver = None;
        self.vehicles[v_idx].respawn_at_ms =
            level_time.saturating_add(self.vehicles[v_idx].spawn.respawn_ms);
        let origin = self.vehicles[v_idx].move_state.origin;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num,
            kind: VehicleSoundKind::Explosion,
            origin,
            server_time_ms: level_time,
        });

        let ejected: Vec<i32> = self.vehicles[v_idx]
            .occupants
            .iter()
            .flatten()
            .copied()
            .collect();
        for occ in ejected {
            self.exit_vehicle(occ, world);
            let _ = self.damage_player(
                occ,
                attacker,
                50,
                DamageCause::new(mods::MOD_EXPLOSIVE, 0),
                Some(origin),
                level_time,
                world,
            );
        }
        true
    }

    /// Repair the nearest damaged friendly or neutral vehicle whose oriented hull is within
    /// [`VEHICLE_REPAIR_REACH`] when `client_num` is an alive unseated Engineer (`PC_ENGINEER`)
    /// with line of sight to the hull (#73, #137).
    pub fn repair_nearest_vehicle(
        &mut self,
        client_num: i32,
        dt_secs: f32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> Option<i32> {
        let (origin, viewheight, team, player_class, seated, alive) = {
            let p = self.players.get(&client_num)?;
            (
                p.pm_ps.origin,
                p.wire_ps.viewheight,
                p.team,
                p.player_class,
                p.seat.is_some(),
                p.health > 0,
            )
        };
        if seated || !alive || dt_secs <= 0.0 || player_class != PC_ENGINEER {
            return None;
        }
        let player_eye = origin + Vec3::new(0.0, 0.0, viewheight as f32);

        let mut best_idx = None;
        let mut best_dist = VEHICLE_REPAIR_REACH;
        for (idx, v) in self.vehicles.iter().enumerate() {
            if v.is_destroyed() || !v.can_team_enter(team) {
                continue;
            }
            if v.health >= v.spec.max_health {
                continue;
            }
            let Some(surface) = hull_closest_point(v, origin) else {
                continue;
            };
            let d = surface.distance(origin);
            if d > best_dist {
                continue;
            }
            let eye_surface = hull_closest_point(v, player_eye).unwrap_or(surface);
            if !hull_point_visible(world, player_eye, eye_surface, v.entity_num) {
                continue;
            }
            best_dist = d;
            best_idx = Some(idx);
        }

        let idx = best_idx?;
        let v = &mut self.vehicles[idx];
        let max_hp = v.spec.max_health;
        v.repair_remainder += VEHICLE_REPAIR_HP_PER_SEC * dt_secs;
        let whole = v.repair_remainder.floor() as i32;
        if whole > 0 {
            v.repair_remainder -= whole as f32;
            v.health = (v.health + whole).min(max_hp);
            self.sound_events.push(VehicleSoundEvent {
                vehicle_entity_num: v.entity_num,
                kind: VehicleSoundKind::Repair,
                origin: v.move_state.origin,
                server_time_ms: level_time,
            });
        }
        Some(v.health)
    }

    fn pick_spawn_for(&self, client_num: i32, team: EntityTeam) -> (Vec3, f32) {
        if let Some(&(origin, yaw_deg, _)) = self.preferred_spawns.get(&client_num) {
            return (origin, yaw_deg);
        }
        let team_spawns: Vec<&PlayerSpawnDef> = self
            .player_spawns
            .iter()
            .filter(|s| s.team == team)
            .collect();
        if !team_spawns.is_empty() {
            let idx = (client_num.max(0) as usize) % team_spawns.len();
            return (team_spawns[idx].origin, team_spawns[idx].yaw_deg);
        }
        if !self.player_spawns.is_empty() {
            let idx = (client_num.max(0) as usize) % self.player_spawns.len();
            return (
                self.player_spawns[idx].origin,
                self.player_spawns[idx].yaw_deg,
            );
        }
        (Vec3::new(0.0, 0.0, 48.0), 0.0)
    }

    fn player_entity_state(&self, client_num: i32, player: &NativePlayer) -> EntityState {
        let mut es = EntityState {
            number: client_num,
            e_type: 1, // ET_PLAYER
            client_num,
            team_num: team_to_wire(player.team),
            solid: encode_box_solid(STAND_MINS, STAND_MAXS),
            ..Default::default()
        };
        es.pos.tr_base = player.wire_ps.origin;
        es.pos.tr_delta = player.wire_ps.velocity;
        es.apos.tr_base = player.wire_ps.viewangles;
        // `BG_PlayerStateToEntityState`: held weapon, stance / firing flags and the predictable
        // event ring, so other clients render the weapon and see it fire.
        es.weapon = player.pm_ps.weapon;
        es.e_flags = player.wire_ps.e_flags & !EF_VEHICLE_SEATED;
        if player.health <= 0 {
            es.e_flags |= EntityFlags::DEAD.bits() as i32;
        }
        // `BG_PlayerStateToEntityState`: active powerups as a bitmask (spawn shield icon).
        if player.wire_ps.powerups[PW_INVULNERABLE] > self.last_frame_time {
            es.powerups |= 1 << PW_INVULNERABLE;
        }
        es.event_sequence = player.es_event_sequence;
        es.events = player.es_events;
        es.event_parms = player.es_event_parms;
        encode_entity_vehicle_seat(&mut es, player.seat);
        es
    }

    fn fire_tank_cannon(
        &mut self,
        vehicle_idx: usize,
        shooter_client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let spec = Arc::clone(&self.vehicles[vehicle_idx].spec);
        if spec.main_cannon_damage <= 0 || level_time < self.vehicles[vehicle_idx].cannon_ready_time
        {
            return;
        }
        let Some((muzzle, dir)) =
            vehicle_cannon_muzzle_with_spec(&self.vehicles[vehicle_idx].move_state, &spec)
        else {
            return;
        };
        let dir = dir.normalize_or_zero();
        if !muzzle.is_finite() || !dir.is_finite() || dir.length_squared() < 1e-4 {
            return;
        }
        let vehicle_ent = self.vehicles[vehicle_idx].entity_num;
        self.vehicles[vehicle_idx].cannon_ready_time =
            level_time.saturating_add(spec.main_cannon_reload_ms);
        self.vehicles[vehicle_idx].cannon_fired_this_tick = true;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num: vehicle_ent,
            kind: VehicleSoundKind::MainCannonFire,
            origin: muzzle,
            server_time_ms: level_time,
        });

        let shooter_team = self
            .players
            .get(&shooter_client)
            .map_or(EntityTeam::Neutral, |p| p.team);
        let shell_spec = OrdnanceSpec {
            kind: OrdnanceKind::TankShell,
            weapon: WP_PANZERFAUST,
            splash_damage: spec.main_cannon_damage,
            splash_radius: spec.main_cannon_splash_radius.max(1.0),
            means_of_death: mods::MOD_EXPLOSIVE,
        };

        // Check immediate muzzle clearance so firing point-blank into a wall or vehicle detonates
        // cleanly at the contact point rather than spawning inside geometry.
        let clear_end = muzzle + dir * 16.0;
        let clear_tr = world.trace_world_and_entities(
            muzzle,
            clear_end,
            Vec3::ZERO,
            Vec3::ZERO,
            vehicle_ent,
            ordnance::MASK_MISSILESHOT,
            false,
        );
        if clear_tr.start_solid || clear_tr.all_solid || clear_tr.fraction < 1.0 {
            let normal = if clear_tr.plane_normal.length_squared() > 1e-4 {
                clear_tr.plane_normal
            } else {
                -dir
            };
            self.detonate_with_hit(
                shell_spec,
                shooter_client,
                shooter_team,
                clear_tr.end_pos,
                normal,
                clear_tr.entity_num,
                level_time,
                world,
            );
            return;
        }

        let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
            tracing::warn!(
                shooter_client,
                vehicle_ent,
                "ordnance entity pool exhausted; tank cannon shell discarded"
            );
            return;
        };
        let shell_speed = if self.vehicles[vehicle_idx].def_id == VehicleDefId::TANK {
            TANK_SHELL_SPEED
        } else if spec.main_cannon_speed > 0.0 {
            spec.main_cannon_speed
        } else {
            TANK_SHELL_SPEED
        };
        let mut delta = dir * shell_speed;
        snap_vector(&mut delta);
        // Flat `TR_LINEAR` flight: a dropping arc made the crosshair useless beyond close range.
        let launch = Launch {
            start: muzzle,
            path: Path::linear(muzzle, delta, level_time),
        };
        let mut shell = LiveOrdnance::new(
            entity_num,
            shell_spec,
            shooter_client,
            shooter_team,
            launch,
            level_time,
        );
        shell.pass_entity = vehicle_ent;
        shell.fuse_at_ms = Some(level_time.saturating_add(12_000));
        shell.expire_at_ms = level_time.saturating_add(13_000);
        self.ordnance.live.push(shell);
    }

    /// Update `wire_ps.server_cursor_hint` / `server_cursor_hint_val` for an on-foot player
    /// aiming at an interactable vehicle (`HINT_ACTIVATE` hand indicator to board, or
    /// `HINT_BUILD` + hull health bar when an Engineer holds Pliers at a damaged friendly vehicle).
    fn update_player_cursor_hint(&mut self, client_num: i32, world: &dyn CollisionWorld) {
        let Some((origin, eye, angles, team, player_class, weapon, eligible)) =
            self.players.get(&client_num).map(|p| {
                let origin = p.wire_ps.origin;
                let eye = origin + Vec3::new(0.0, 0.0, p.wire_ps.viewheight as f32);
                let eligible = !p.spectator && p.health > 0 && p.seat.is_none();
                (
                    origin,
                    eye,
                    p.wire_ps.viewangles,
                    p.team,
                    p.player_class,
                    p.wire_ps.weapon,
                    eligible,
                )
            })
        else {
            return;
        };

        let mut hint = HINT_NONE;
        let mut hint_val = 0;
        if eligible && eye.is_finite() && angles.is_finite() {
            let (forward, _, _) = angle_vectors(angles);
            let end = eye + forward * VEHICLE_ENTER_RADIUS;
            let tr = world.trace_world_and_entities(
                eye,
                end,
                Vec3::ZERO,
                Vec3::ZERO,
                client_num,
                MASK_PLAYERSOLID,
                false,
            );
            if tr.fraction < 1.0
                && let Some(v_idx) = self.vehicle_index(tr.entity_num)
            {
                let v = &self.vehicles[v_idx];
                let hull_dist =
                    hull_closest_point(v, origin).map_or(f32::INFINITY, |p| p.distance(origin));
                let center_dist = origin.distance(v.move_state.origin);
                let within_repair =
                    hull_dist <= VEHICLE_REPAIR_REACH || center_dist <= VEHICLE_REPAIR_RADIUS;
                let within_enter =
                    hull_dist <= VEHICLE_ENTER_REACH || center_dist <= VEHICLE_ENTER_RADIUS;

                if player_class == PC_ENGINEER
                    && weapon == WP_PLIERS
                    && !v.is_destroyed()
                    && v.health < v.spec.max_health
                    && v.can_team_enter(team)
                    && within_repair
                {
                    hint = HINT_BUILD;
                    hint_val = ((v.health as f32 / v.spec.max_health.max(1) as f32) * 255.0)
                        .round()
                        .clamp(1.0, 255.0) as i32;
                } else if !v.is_destroyed()
                    && v.can_team_enter(team)
                    && v.first_free_seat().is_some()
                    && within_enter
                {
                    hint = HINT_ACTIVATE;
                }
            }
        }

        if let Some(player) = self.players.get_mut(&client_num) {
            player.wire_ps.server_cursor_hint = hint;
            player.wire_ps.server_cursor_hint_val = hint_val;
        }
    }

    fn fire_tank_top_mg(
        &mut self,
        vehicle_idx: usize,
        shooter_client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let spec = Arc::clone(&self.vehicles[vehicle_idx].spec);
        if spec.top_mg_damage <= 0
            || self.vehicles[vehicle_idx].top_mg_overheated
            || level_time < self.vehicles[vehicle_idx].top_mg_next_fire_time
        {
            return;
        }
        let Some((muzzle, dir)) =
            vehicle_top_mg_muzzle_with_spec(&self.vehicles[vehicle_idx].move_state, &spec)
        else {
            return;
        };
        let vehicle_ent = self.vehicles[vehicle_idx].entity_num;
        self.vehicles[vehicle_idx].top_mg_next_fire_time =
            level_time.saturating_add(spec.top_mg_fire_interval_ms);
        self.vehicles[vehicle_idx].top_mg_heat = (self.vehicles[vehicle_idx].top_mg_heat
            + f32::from(spec.top_mg_heat_per_shot))
        .min(255.0);
        if self.vehicles[vehicle_idx].top_mg_heat >= 255.0 {
            self.vehicles[vehicle_idx].top_mg_overheated = true;
        }
        self.vehicles[vehicle_idx].mg_fired_this_tick = true;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num: vehicle_ent,
            kind: VehicleSoundKind::TopMgFire,
            origin: muzzle,
            server_time_ms: level_time,
        });

        self.apply_hitscan_ray(
            shooter_client,
            vehicle_ent,
            muzzle,
            dir,
            spec.top_mg_damage,
            level_time,
            world,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_hitscan_ray(
        &mut self,
        shooter_client: i32,
        pass_ent: i32,
        origin: Vec3,
        dir: Vec3,
        damage: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let shot = HitscanShot {
            damage,
            range: VEHICLE_WEAPON_MAX_RANGE,
            falloff: false,
            headshot_bonus: false,
            cause: DamageCause::new(mods::MOD_MACHINEGUN, 0),
        };
        self.apply_hitscan_shot(
            shooter_client,
            pass_ent,
            origin,
            dir,
            shot,
            level_time,
            world,
        );
    }

    /// A seated truck-bed passenger firing their held weapon (#137): the weapon's own damage,
    /// spread, fall-off, head shots and fire rate, its clip (reloaded from reserve while seated)
    /// and the shot mirrored on their entity. Explosives and tools do not fire from a seat.
    #[allow(clippy::too_many_arguments)]
    fn fire_passenger_weapon(
        &mut self,
        client_num: i32,
        vehicle_ent: i32,
        eye: Vec3,
        aim_angles: Vec3,
        server_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        if server_time < p.next_personal_fire_ms {
            return;
        }
        let weapon = p.pm_ps.weapon;
        let Some(bw) = bullet_weapon_params(weapon) else {
            return;
        };
        let wd = weapon_entry(weapon);
        if wd.use_ammo {
            let clip = weapon_slot(wd.clip_index);
            if p.pm_ps.ammoclip[clip] <= 0 {
                let reserve = weapon_slot(wd.ammo_index);
                let take = p.pm_ps.ammo[reserve].min(wd.max_clip).max(0);
                if take == 0 {
                    return;
                }
                p.pm_ps.ammo[reserve] -= take;
                p.pm_ps.ammoclip[clip] = take;
                p.wire_ps.ammo[reserve] = clamp_i16(p.pm_ps.ammo[reserve]);
                p.wire_ps.ammoclip[clip] = clamp_i16(take);
                p.next_personal_fire_ms =
                    server_time.saturating_add(wd.reload_time.max(PASSENGER_WEAPON_INTERVAL_MS));
                return;
            }
            p.pm_ps.ammoclip[clip] -= 1;
            p.wire_ps.ammoclip[clip] = clamp_i16(p.pm_ps.ammoclip[clip]);
        }
        p.next_personal_fire_ms =
            server_time.saturating_add(wd.next_shot_time.max(PASSENGER_WEAPON_INTERVAL_MS));
        p.fired_since_spawn = true;
        p.wire_ps.powerups[PW_INVULNERABLE] = 0;
        p.push_entity_event(EV_FIRE_WEAPON, 0);
        let aim_spread = p.pm_ps.aim_spread_scale;
        let Some(dir) = self.bullet_direction(weapon, bw, aim_angles, aim_spread, false, false)
        else {
            return;
        };
        let shot = HitscanShot::for_bullet_weapon(weapon, bw);
        self.apply_hitscan_shot(client_num, vehicle_ent, eye, dir, shot, server_time, world);
    }

    /// Lag-compensated hitscan along `origin + dir * shot.range` against exposed enemy players
    /// (antilag-rewound vehicle occupants) and soft-skinned enemy vehicles, behind world and
    /// vehicle-hull occlusion, with friendly fire blocked.
    #[allow(clippy::too_many_arguments)]
    fn apply_hitscan_shot(
        &mut self,
        shooter_client: i32,
        pass_ent: i32,
        origin: Vec3,
        dir: Vec3,
        shot: HitscanShot,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let damage = shot.damage;
        let (rewind_ms, antilag_time) = self.shooter_antilag_target(shooter_client, level_time);
        let end = origin + dir * shot.range.clamp(0.0, VEHICLE_WEAPON_MAX_RANGE);
        let full_tr = world.trace_world_and_entities(
            origin,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            pass_ent,
            MASK_SHOT,
            false,
        );
        let world_tr = if self.vehicle_index(full_tr.entity_num).is_some() {
            world.box_trace(origin, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SHOT)
        } else {
            full_tr
        };
        let world_max_t = origin.distance(world_tr.end_pos);

        // Locate closest solid vehicle hull along `[0, world_max_t]`, rewound via
        // `sample_antilag_at` when shooter ping/rewind is non-zero (#73).
        let mut closest_veh_hit: Option<(usize, i32, f32)> = None;
        if rewind_ms > 0 {
            for (idx, v) in self.vehicles.iter().enumerate() {
                if v.entity_num == pass_ent || v.dormant {
                    continue;
                }
                let (bmin, bmax) = v.sample_antilag_at(level_time, antilag_time).map_or_else(
                    || vehicle_world_bounds_with_spec(&v.move_state, &v.spec),
                    |s| s.hull_bounds,
                );
                if let Some(t) = ray_aabb_distance(origin, dir, bmin, bmax, world_max_t)
                    && closest_veh_hit.is_none_or(|(_, _, best)| t < best)
                {
                    closest_veh_hit = Some((idx, v.entity_num, t));
                }
            }
        } else if let Some(hit_idx) = self.vehicle_index(full_tr.entity_num)
            && full_tr.entity_num != pass_ent
        {
            closest_veh_hit = Some((
                hit_idx,
                full_tr.entity_num,
                origin.distance(full_tr.end_pos),
            ));
        }

        let solid_max_t = closest_veh_hit.map_or(world_max_t, |(_, _, vt)| world_max_t.min(vt));
        let shooter_team = self
            .players
            .get(&shooter_client)
            .map_or(EntityTeam::Neutral, |p| p.team);

        // Check exposed enemies (infantry + exposed vehicle occupants) along the ray.
        let mut hit_player: Option<(i32, f32, bool)> = None;
        for (&cid, player) in &self.players {
            if cid == shooter_client || player.health <= 0 {
                continue;
            }
            if shooter_team != EntityTeam::Neutral && player.team == shooter_team {
                continue;
            }
            let mut target_origin = player.wire_ps.origin;
            let mut allow_past_own_truck_hull: Option<i32> = None;
            if let Some(seat) = player.seat
                && let Some(v) = self.vehicle_by_entity(seat.vehicle_entity_num)
            {
                let seat_spec = v.spec.seats.get(usize::from(seat.seat_index));
                let exposed = seat_spec.is_some_and(|s| s.exposed);
                if !exposed {
                    // Enclosed seat (e.g. Tank driver) is protected from small-arms fire.
                    continue;
                }
                if !v.spec.tracked || seat_spec.is_some_and(|s| s.can_fire_personal_weapon) {
                    // Open-top / open-bed occupants sit inside the hull AABB and remain hittable
                    // past the vehicle's own solid hull (#73, #168).
                    allow_past_own_truck_hull = Some(seat.vehicle_entity_num);
                }
                if rewind_ms > 0
                    && let Some(sample) = v.sample_antilag_at(level_time, antilag_time)
                    && let Some(&(_, _, rewound)) = sample
                        .exposed_occupants_slice()
                        .iter()
                        .find(|&&(occ, sidx, _)| occ == cid && sidx == seat.seat_index)
                {
                    target_origin = rewound;
                }
            }

            let effective_max_t = match (allow_past_own_truck_hull, closest_veh_hit) {
                (Some(truck_ent), Some((_, hit_ent, _))) if hit_ent == truck_ent => world_max_t,
                _ => solid_max_t,
            };

            let to_body = (target_origin + Vec3::new(0.0, 0.0, 24.0)) - origin;
            let along = to_body.dot(dir);
            if along <= 0.0 || along > effective_max_t {
                continue;
            }
            let body_perp_sq = (to_body - dir * along).length_squared();
            let to_head = (target_origin + Vec3::new(0.0, 0.0, 48.0)) - origin;
            let head_along = to_head.dot(dir);
            let head_hit = head_along > 0.0
                && head_along <= effective_max_t
                && (to_head - dir * head_along).length_squared() <= 14.0 * 14.0;
            if (body_perp_sq <= 28.0 * 28.0 || head_hit)
                && hit_player.is_none_or(|(_, best, _)| along < best)
            {
                hit_player = Some((cid, along, head_hit));
            }
        }

        if let Some((victim, along, headshot)) = hit_player {
            let damage = hitscan_player_damage(shot, along, headshot);
            self.push_combat_event(HostCombatEvent {
                attacker: shooter_client,
                victim,
                hit: true,
                headshot,
                indirect: false,
                damage,
                time_ms: level_time,
            });
            let cause = DamageCause {
                headshot: headshot && shot.headshot_bonus,
                ..shot.cause
            };
            let _ = self.damage_player(
                victim,
                shooter_client,
                damage,
                cause,
                Some(origin),
                level_time,
                world,
            );
            return;
        }

        self.push_combat_event(HostCombatEvent {
            attacker: shooter_client,
            victim: -1,
            hit: false,
            headshot: false,
            indirect: false,
            damage: 0,
            time_ms: level_time,
        });
        // A `misc_mg42` tripod stopped the round (S3).
        self.mg42_bullet_hit(full_tr.entity_num, shooter_client, damage, world);

        // Light weapons can still damage enemy soft-skinned vehicles (`bullet > 0.0`), while
        // built-in Transport Truck keeps its exact `damage / 2` formula.
        if let Some((hit_idx, hit_ent, _)) = closest_veh_hit
            && !self.is_friendly_vehicle(hit_idx, shooter_team)
        {
            let v = &self.vehicles[hit_idx];
            let hull_dmg = if v.def_id == VehicleDefId::TRANSPORT_TRUCK {
                damage / 2
            } else {
                let mult = v.spec.damage_multipliers.bullet;
                if mult > 0.0 {
                    ((damage as f32) * mult).round() as i32
                } else {
                    0
                }
            };
            if hull_dmg > 0 {
                self.damage_vehicle_by(shooter_client, hit_ent, hull_dmg, level_time, world);
            }
        }
    }

    fn kill_player(&mut self, client_num: i32, level_time: i32, world: &dyn CollisionWorld) {
        self.exit_vehicle(client_num, world);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.health = 0;
            p.wire_ps.stats[STAT_HEALTH] = 0;
            p.pm_ps.pm_type = PmType::Dead;
            p.wire_ps.pm_type = PmType::Dead as i32;
            p.pm_ps.velocity = Vec3::ZERO;
            p.wire_ps.velocity = Vec3::ZERO;
            p.pm_ps
                .eflags
                .remove(EntityFlags::FIRING | EntityFlags::ZOOMING);
            p.pm_ps.eflags.insert(EntityFlags::DEAD);
            p.wire_ps.e_flags = (p.wire_ps.e_flags
                & !((EntityFlags::FIRING | EntityFlags::ZOOMING).bits() as i32))
                | EntityFlags::DEAD.bits() as i32;
            // Wounded (revivable) until tapping out (`PMF_LIMBO`) or the respawn delay ends.
            p.pm_ps.pm_flags.remove(PmFlags::LIMBO);
            p.wire_ps.pm_flags &= !(PmFlags::LIMBO.bits() as i32);
            p.wire_ps.powerups[PW_INVULNERABLE] = 0;
            p.died_at_ms = level_time;
            p.respawn_at_ms = level_time.saturating_add(PLAYER_RESPAWN_DELAY_MS);
            self.pending_territory_events
                .push(format!("player_died:{client_num}"));
        }
    }

    fn respawn_player(&mut self, client_num: i32, level_time: i32) {
        let Some((team, raw_angles)) = self
            .players
            .get(&client_num)
            .filter(|p| !p.spectator)
            .map(|p| (p.team, p.last_raw_cmd_angles))
        else {
            return;
        };
        let used_rally = self
            .preferred_spawns
            .get(&client_num)
            .is_some_and(|&(_, _, is_rally)| is_rally);
        let (origin, yaw_deg) = self.pick_spawn_for(client_num, team);
        let target_angles = Vec3::new(0.0, yaw_deg, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, raw_angles);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.pm_ps.command_time = level_time;
            // `ClientSpawn`: the latched class / weapons take effect now.
            p.spawn_at(origin, target_angles, delta_wire, delta_deg, level_time);
        }
        self.finish_spawn(client_num, level_time);
        // The fresh loadout has a new satchel: the old one (and its detonator) is gone.
        self.remove_owned_satchels(client_num, level_time);
        if used_rally {
            self.pending_territory_events
                .push(format!("rally_consumed:{client_num}"));
        }
    }

    /// `Bullet_Endpos` direction for a bullet `weapon` fired along `angles`: the spread grows
    /// with `aimSpreadScale` (at least 15%), doubles in the air, and a braced (crouched / prone)
    /// unset MG is tighter. Scoped rifles fire dead straight.
    #[allow(clippy::too_many_arguments)]
    fn bullet_direction(
        &mut self,
        weapon: i32,
        bw: BulletWeapon,
        angles: Vec3,
        aim_spread: i32,
        airborne: bool,
        braced: bool,
    ) -> Option<Vec3> {
        let (forward, right, up) = angle_vectors(angles);
        let forward = forward.normalize_or_zero();
        if forward == Vec3::ZERO {
            return None;
        }
        if bw.scoped || !self.bullet_spread || bw.spread <= 0.0 {
            return Some(forward);
        }
        let mut aim_scale = (aim_spread as f32 / 255.0 + 0.15).min(1.0);
        if airborne {
            aim_scale = 2.0;
        }
        let mut spread = bw.spread * aim_scale;
        if braced && (weapon == WP_MOBILE_MG42 || weapon == WP_MOBILE_BROWNING) {
            spread *= 0.6;
        }
        let r = self.crandom() * spread;
        let u = self.crandom() * spread;
        let spread_dir = (forward * BULLET_RANGE + right * r + up * u).normalize_or_zero();
        Some(if spread_dir == Vec3::ZERO {
            forward
        } else {
            spread_dir
        })
    }

    /// `FireWeapon` for one `EV_FIRE_WEAPON*` pmove raised: a lag-compensated bullet with the
    /// weapon's damage, spread and range; a networked missile / charge for explosives (#137);
    /// medic / field ops packs, syringe revives, satchel detonation, pliers work on charges and
    /// binocular artillery for the class tools.
    fn fire_infantry_weapon(
        &mut self,
        client_num: i32,
        shot: FiredShot,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let weapon = shot.weapon;
        let Some((eye, angles, aim_spread, airborne, braced)) =
            self.players.get(&client_num).map(|p| {
                (
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    p.pm_ps.view_angles,
                    p.pm_ps.aim_spread_scale,
                    p.pm_ps.ground_entity_num == ENTITYNUM_NONE,
                    p.pm_ps.pm_flags.contains(PmFlags::DUCKED)
                        || p.pm_ps.eflags.contains(EntityFlags::PRONE),
                )
            })
        else {
            return;
        };
        if !eye.is_finite() || !angles.is_finite() {
            return;
        }

        // `PM_Weapon` raises `EV_FIRE_WEAPON` with parm 1 for a zoomed field ops (binoculars).
        if shot.event == EV_FIRE_WEAPON && shot.parm == 1 {
            self.call_artillery(client_num, level_time, world);
            return;
        }
        match weapon {
            WP_MEDKIT => return self.throw_pack(client_num, PackKind::Health, level_time, world),
            WP_AMMO => return self.throw_pack(client_num, PackKind::Ammo, level_time, world),
            WP_MEDIC_SYRINGE => return self.syringe_revive(client_num, level_time, world),
            WP_SATCHEL_DET => return self.detonate_satchels(client_num, level_time, world),
            // Emplaced guns first, like `Weapon_Engineer` (S3).
            WP_PLIERS if self.mg42_try_repair(client_num, level_time, world) => return,
            WP_PLIERS => return self.pliers_charge_work(client_num, level_time),
            WP_BINOCULARS => return,
            _ => {}
        }
        if let Some(spec) = ordnance_spec(weapon) {
            self.launch_ordnance(client_num, spec, shot.fuse_ms, level_time, world);
            return;
        }

        let Some(bw) = bullet_weapon_params(weapon) else {
            return;
        };
        let Some(dir) = self.bullet_direction(weapon, bw, angles, aim_spread, airborne, braced)
        else {
            return;
        };
        let shot = HitscanShot::for_bullet_weapon(weapon, bw);
        self.apply_hitscan_shot(client_num, client_num, eye, dir, shot, level_time, world);
    }

    /// `PickTeam`: the playing team with fewer players (ties keep the current team, else follow
    /// client-number parity like `client_begin`'s auto-balance).
    fn auto_team(&self, client_num: i32) -> EntityTeam {
        let (mut axis, mut allies) = (0usize, 0usize);
        for (&cid, p) in &self.players {
            if cid == client_num || p.spectator {
                continue;
            }
            match p.team {
                EntityTeam::Axis => axis += 1,
                EntityTeam::Allies => allies += 1,
                EntityTeam::Neutral => {}
            }
        }
        match axis.cmp(&allies) {
            std::cmp::Ordering::Less => EntityTeam::Axis,
            std::cmp::Ordering::Greater => EntityTeam::Allies,
            std::cmp::Ordering::Equal => match self.players.get(&client_num) {
                Some(p) if !p.spectator && p.team != EntityTeam::Neutral => p.team,
                _ if client_num % 2 == 0 => EntityTeam::Axis,
                _ => EntityTeam::Allies,
            },
        }
    }

    /// Latch a class / weapon pick on the player's current team (`Cmd_Team_f` without a team
    /// change): it takes effect at the next spawn, or immediately while
    /// [`NativePlayer::can_reequip_in_place`]. Spectators must join a team first.
    fn select_class(
        &mut self,
        client_num: i32,
        class: Option<i32>,
        weapon1: i32,
        weapon2: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let now = self.last_frame_time;
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        if p.spectator {
            return;
        }
        let class = class.map_or(p.latched_class, bg_classes::sanitize_class);
        let (primary, secondary) = latched_weapons(p, p.team, class, weapon1, weapon2);
        p.latched_class = class;
        p.primary_weapon = primary;
        p.secondary_weapon = secondary;
        let reequip = p.can_reequip_in_place(now);
        p.has_chosen_team = true;
        if reequip {
            p.apply_spawn_loadout(now);
            let (team_wire, applied_class) = (p.wire_team(), p.player_class);
            publish_player_info(engine, client_num, team_wire, applied_class);
        }
    }

    /// `team <r|b|s|axis|allies|spectator|auto> [class] [weapon1] [weapon2]` (limbo "OK" and the
    /// cgame's `class` command): join / switch / spectate, or latch a class pick on the current
    /// team. Untrusted classes and weapons are clamped to the class tables.
    fn handle_team_command(&mut self, client_num: i32, engine: &mut dyn GameEngineBridge) {
        let Some(choice) = parse_team_command(&engine.argv(1)) else {
            return;
        };
        let requested_class = parse_player_class(&engine.argv(2));
        let weapon1 = parse_weapon_arg(&engine.argv(3));
        let weapon2 = parse_weapon_arg(&engine.argv(4));
        let Some((cur_team, spectator, has_chosen, last_switch, raw_angles)) =
            self.players.get(&client_num).map(|p| {
                (
                    p.team,
                    p.spectator,
                    p.has_chosen_team,
                    p.last_team_switch_ms,
                    p.last_raw_cmd_angles,
                )
            })
        else {
            return;
        };
        let now = self.last_frame_time;

        let new_team = match choice {
            TeamChoice::Spectator => {
                if !spectator {
                    let world = engine.collision_world();
                    self.exit_vehicle(client_num, world);
                    self.ordnance.remove_owned(client_num, now);
                    if let Some(p) = self.players.get_mut(&client_num) {
                        p.become_spectator();
                        p.has_chosen_team = true;
                        p.last_team_switch_ms = Some(now);
                        let class = p.latched_class;
                        publish_player_info(engine, client_num, TEAM_SPECTATOR, class);
                    }
                }
                return;
            }
            TeamChoice::Auto => self.auto_team(client_num),
            TeamChoice::Team(team) => team,
        };

        if !spectator && new_team == cur_team {
            self.select_class(client_num, requested_class, weapon1, weapon2, engine);
            return;
        }

        // Joining from spectator or switching sides respawns with the selection, rate limited
        // once the player has picked a team (no instant-heal spam).
        if has_chosen
            && let Some(last) = last_switch
            && now.saturating_sub(last) < TEAM_SWITCH_COOLDOWN_MS
        {
            engine.send_server_command(client_num, "cp \"Wait before switching teams again.\"");
            return;
        }
        let world = engine.collision_world();
        self.exit_vehicle(client_num, world);
        // Charges, mines and packs do not change sides with their owner.
        self.ordnance.remove_owned(client_num, now);
        let (origin, yaw) = self.pick_spawn_for(client_num, new_team);
        let target_angles = Vec3::new(0.0, yaw, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, raw_angles);
        if let Some(p) = self.players.get_mut(&client_num) {
            let class = requested_class.map_or(p.latched_class, bg_classes::sanitize_class);
            let (primary, secondary) = latched_weapons(p, new_team, class, weapon1, weapon2);
            p.team = new_team;
            p.latched_class = class;
            p.primary_weapon = primary;
            p.secondary_weapon = secondary;
            p.has_chosen_team = true;
            p.last_team_switch_ms = Some(now);
            p.spawn_at(origin, target_angles, delta_wire, delta_deg, now);
            let (team_wire, applied_class) = (p.wire_team(), p.player_class);
            publish_player_info(engine, client_num, team_wire, applied_class);
        }
        self.finish_spawn(client_num, now);
    }

    /// Synchronize seated player transforms and gunner-only `cur_weap_heat` for a single vehicle
    /// (`vehicle_idx`), avoiding an `O(V * S)` sweep on every seated `usercmd` (#73, #79).
    fn sync_vehicle_occupants(&mut self, vehicle_idx: usize) {
        let Some(vehicle) = self.vehicles.get(vehicle_idx) else {
            return;
        };
        let seat_count = vehicle.spec.seats.len().min(WIRE_MAX_VEHICLE_SEATS);
        let velocity = vehicle.move_state.velocity;
        let top_mg_heat = vehicle.top_mg_heat.round() as i32;
        for (seat_idx, seat_spec) in vehicle.spec.seats.iter().enumerate().take(seat_count) {
            let Some(cid) = vehicle.occupants[seat_idx] else {
                continue;
            };
            if let Some(pose) = vehicle_seat_world_transform_with_spec(
                &vehicle.move_state,
                &vehicle.spec,
                seat_idx as u8,
            ) && let Some(player) = self.players.get_mut(&cid)
            {
                player.pm_ps.origin = pose.origin;
                player.pm_ps.velocity = velocity;
                player.wire_ps.origin = pose.origin;
                player.wire_ps.velocity = velocity;
                player.wire_ps.cur_weap_heat = if seat_spec.role == SeatRole::Gunner {
                    top_mg_heat
                } else {
                    0
                };
            }
        }
    }
}

impl GameHost for NativeVehicleGameHost {
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        _restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        for v in self.vehicles.drain(..) {
            engine.unlink_entity(v.entity_num);
        }
        // xorshift32 must never be seeded with zero.
        self.rng_state = (random_seed as u32) | 1;
        self.players.clear();
        self.preferred_spawns.clear();
        self.supplied_clients.clear();
        self.territory_sync_scratch.clear();
        self.pending_territory_events.clear();
        self.sound_events.clear();
        self.combat_events.clear();
        self.votes.reset(engine);
        self.last_frame_time = level_time;

        let ent_str = engine.collision_world().entity_string().to_owned();
        self.player_spawns = parse_player_spawns(&ent_str);
        self.vehicle_pads.reset(level_time);
        let (loaded_defs, from_cs) = LoadedVehicleDefs::load_from_bridge(engine);
        if !from_cs {
            loaded_defs.publish_configstrings(&ent_str, |idx, val| {
                engine.set_configstring(idx, val);
            });
        }
        self.vehicle_defs = loaded_defs;
        let vehicle_spawns =
            parse_vehicle_spawns_with_registry(&ent_str, &self.vehicle_defs.registry);

        for (idx, spawn) in vehicle_spawns.into_iter().enumerate() {
            let Some(spec) = self.vehicle_defs.spec_arc(spawn.def_id) else {
                tracing::warn!(
                    def_id = spawn.def_id.0,
                    vehicle_type = %spawn.vehicle_type_name,
                    "missing runtime spec for registered vehicle_spawn; skipping"
                );
                continue;
            };
            let ent_num = VEHICLE_ENTITY_BASE + idx as i32;
            let mut vehicle = ServerVehicle::from_spawn_with_spec(ent_num, spawn, spec, level_time);
            settle_vehicle_on_ground(&mut vehicle, engine.collision_world());
            if vehicle.spawn.is_gated() {
                // Territory / objective gated pads spawn from `run_frame` once allowed (S1).
                vehicle.make_dormant(level_time);
                self.vehicles.push(vehicle);
                continue;
            }
            let linked = vehicle.to_linked_entity();
            self.vehicles.push(vehicle);
            engine.link_entity(linked);
        }

        // Ordnance, packs and temp events use the slots after the vehicles (#137).
        self.ordnance = OrdnanceState::new(VEHICLE_ENTITY_BASE, self.vehicles.len());
        self.next_regen_ms = level_time.saturating_add(1_000);
        // Clients predict the class charge bar with the same times pmove uses here.
        engine.set_configstring(CS_CHARGETIMES, &charge_times_configstring());
        // `misc_mg42` emplacements (S3).
        self.mg42_init(&ent_str, level_time, engine);
        // `egw_objective` / cabinets (S2).
        self.objectives_init(&ent_str, level_time, engine);

        Ok(())
    }

    fn shutdown(&mut self, _restart: bool, engine: &mut dyn GameEngineBridge) {
        for v in self.vehicles.drain(..) {
            engine.unlink_entity(v.entity_num);
        }
        self.mg42_shutdown(engine);
        self.objectives_shutdown(engine);
        self.players.clear();
        self.preferred_spawns.clear();
        self.supplied_clients.clear();
        self.territory_sync_scratch.clear();
        self.pending_territory_events.clear();
        self.sound_events.clear();
        self.combat_events.clear();
        self.ordnance = OrdnanceState::default();
        self.last_frame_time = 0;
        self.votes.clear_local();
    }

    fn client_connect(
        &mut self,
        _client_num: i32,
        _first_time: bool,
        _is_bot: bool,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        Ok(None)
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.sync_territory_client_from_bridge(client_num, engine);
        let team = if client_num % 2 == 0 {
            EntityTeam::Axis
        } else {
            EntityTeam::Allies
        };
        let (spawn_origin, yaw_deg) = self.pick_spawn_for(client_num, team);
        let now = self.last_frame_time;
        let target_angles = Vec3::new(0.0, yaw_deg, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, [0; 3]);
        let pm_ps = PmovePlayerState {
            origin: spawn_origin,
            view_angles: target_angles,
            delta_angles: delta_deg,
            command_time: now,
            view_height: STAND_VIEWHEIGHT,
            ..Default::default()
        };
        let mut wire_ps = PlayerState {
            client_num,
            origin: spawn_origin,
            viewangles: target_angles,
            delta_angles: delta_wire,
            command_time: now,
            viewheight: STAND_VIEWHEIGHT,
            team_num: team_to_wire(team),
            ..Default::default()
        };
        wire_ps.stats[STAT_HEALTH] = 100;
        // `ps.persistant[PERS_TEAM]`: clients treat a player without a team as a spectator.
        wire_ps.persistant[PERS_TEAM] = team_to_wire(team) as i16;
        // `PERS_RESPAWNS_LEFT` (`7`): `-1` = unlimited lives (default `0` means no lives left).
        wire_ps.persistant[7] = -1;

        // Auto-balanced team with the default (soldier) loadout until the client picks its own
        // team / class in limbo.
        let mut player = NativePlayer::new(pm_ps, wire_ps, team, now, target_angles);
        player.spawn_at(spawn_origin, target_angles, delta_wire, delta_deg, now);
        let (team_wire, player_class) = (player.wire_team(), player.player_class);
        self.players.insert(client_num, player);
        self.finish_spawn(client_num, now);
        publish_player_info(engine, client_num, team_wire, player_class);
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if let Some((team_wire, player_class)) = self
            .players
            .get(&client_num)
            .map(|p| (p.wire_team(), p.player_class))
        {
            publish_player_info(engine, client_num, team_wire, player_class);
        }
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let world = engine.collision_world();
        self.exit_vehicle(client_num, world);
        self.players.remove(&client_num);
        self.ordnance.remove_owned(client_num, self.last_frame_time);
        self.preferred_spawns.remove(&client_num);
        self.supplied_clients.remove(&client_num);
        if let Some(cs_idx) = usize::try_from(client_num)
            .ok()
            .and_then(player_configstring_index)
        {
            engine.set_configstring(cs_idx, "");
        }
        self.votes
            .client_disconnected(client_num, self.players.len(), engine);
        Ok(())
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if self.votes.handle_client_command(
            client_num,
            self.players.len(),
            self.last_frame_time,
            engine,
        ) {
            return Ok(());
        }
        let cmd = engine.argv(0);
        if cmd.eq_ignore_ascii_case("seat") {
            // `seat <N>` is 1-based like the seat list on the vehicle HUD; bare `seat` cycles
            // to the next free seat.
            let requested = if engine.argc() >= 2 {
                engine
                    .argv(1)
                    .parse::<u8>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
            } else {
                None
            };
            let _ = self.switch_seat(client_num, requested);
        } else if (cmd.eq_ignore_ascii_case("class") || cmd.eq_ignore_ascii_case("setclass"))
            && engine.argc() >= 2
        {
            // `class <s|m|e|f|c|0-4|name> [weapon1] [weapon2]`: like a same-team `team` pick,
            // latched for the next spawn.
            if let Some(new_class) = parse_player_class(&engine.argv(1)) {
                let weapon1 = parse_weapon_arg(&engine.argv(2));
                let weapon2 = parse_weapon_arg(&engine.argv(3));
                self.select_class(client_num, Some(new_class), weapon1, weapon2, engine);
            }
        } else if cmd.eq_ignore_ascii_case("team") && engine.argc() >= 2 {
            self.handle_team_command(client_num, engine);
        } else if cmd.eq_ignore_ascii_case("forcetapout")
            || cmd.eq_ignore_ascii_case("tapout")
            || cmd.eq_ignore_ascii_case("limbo")
        {
            // Give up on a revive and respawn as soon as allowed (#137, #156).
            self.tap_out(client_num, self.last_frame_time);
        } else if cmd.eq_ignore_ascii_case("kill") {
            let world = engine.collision_world();
            self.kill_player(client_num, self.last_frame_time, world);
        } else if cmd.eq_ignore_ascii_case("vsay_team") && engine.argc() >= 2 {
            let macro_id: String = engine
                .argv(1)
                .chars()
                .filter(|c| !c.is_control() && *c != '"')
                .take(48)
                .collect();
            let (sender_team, sender_spec) = self
                .players
                .get(&client_num)
                .map_or((EntityTeam::Neutral, false), |p| (p.team, p.spectator));
            let line = format!("vtchat 0 {client_num} 0 {macro_id}");
            let recipients: Vec<i32> = self
                .players
                .iter()
                .filter(|(_, p)| {
                    if sender_spec {
                        p.spectator
                    } else {
                        sender_team == EntityTeam::Neutral || p.team == sender_team
                    }
                })
                .map(|(&cid, _)| cid)
                .collect();
            for cid in recipients {
                engine.send_server_command(cid, &line);
            }
        } else if (cmd.eq_ignore_ascii_case("say") || cmd.eq_ignore_ascii_case("say_team"))
            && engine.argc() > 1
        {
            let mut msg = String::new();
            for i in 1..engine.argc() {
                if i > 1 {
                    msg.push(' ');
                }
                msg.push_str(&engine.argv(i));
            }
            let safe: String = msg
                .chars()
                .filter(|c| !c.is_control())
                .map(|c| if c == '"' { '\'' } else { c })
                .take(256)
                .collect();
            let name = sanitized_player_name(engine, client_num);
            if cmd.eq_ignore_ascii_case("say_team") {
                let (sender_team, sender_spec) = self
                    .players
                    .get(&client_num)
                    .map_or((EntityTeam::Neutral, false), |p| (p.team, p.spectator));
                let line = format!("tchat \"{name}: {safe}\"");
                // Spectators only talk to spectators.
                let recipients: Vec<i32> = self
                    .players
                    .iter()
                    .filter(|(_, p)| {
                        if sender_spec {
                            p.spectator
                        } else {
                            sender_team == EntityTeam::Neutral || p.team == sender_team
                        }
                    })
                    .map(|(&cid, _)| cid)
                    .collect();
                for cid in recipients {
                    engine.send_server_command(cid, &line);
                }
            } else {
                engine.send_server_command(-1, &format!("chat \"{name}: {safe}\""));
            }
        } else if cmd.eq_ignore_ascii_case("resupply") {
            self.sync_territory_client_from_bridge(client_num, engine);
            if !self.client_supplied(client_num) {
                engine.send_server_command(
                    client_num,
                    "cpm \"Resupply disabled: region is cut off from HQ!\"",
                );
            } else if self.resupply_player(client_num, 25, 30) {
                engine.send_server_command(client_num, "cpm \"Resupplied health and ammo.\"");
            } else {
                engine.send_server_command(client_num, "cpm \"Cannot resupply right now.\"");
            }
        }
        Ok(())
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let cmd = engine.get_usercmd(client_num);
        let Some((prev_activate, alive, delta_wire, prev_cmd_time)) =
            self.players.get(&client_num).map(|p| {
                (
                    p.prev_activate_down,
                    p.health > 0,
                    p.wire_ps.delta_angles,
                    p.last_cmd_time,
                )
            })
        else {
            return Ok(());
        };

        let activate_down = (cmd.buttons & buttons::BUTTON_ACTIVATE) != 0;
        let activate_pressed = activate_down && !prev_activate;
        if let Some(p) = self.players.get_mut(&client_num) {
            p.prev_activate_down = activate_down;
            p.last_raw_cmd_angles = cmd.angles;
        }

        // Spectators fly freely (`PM_SPECTATOR`): no body, weapons or vehicle use.
        if let Some(p) = self.players.get_mut(&client_num)
            && p.spectator
        {
            let input = PmoveInput {
                server_time: cmd.server_time,
                angles: Vec3::new(
                    short2angle(cmd.angles[0] as i16),
                    short2angle(cmd.angles[1] as i16),
                    short2angle(cmd.angles[2] as i16),
                ),
                buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
                wbuttons: WButtons::empty(),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                double_tap: 0,
                weapon: 0,
            };
            p.pm_ps.pm_type = PmType::Spectator;
            let world_adapter = CollisionWorldPmoveAdapter(engine.collision_world());
            pmove(&mut p.pm_ps, &input, &world_adapter, &self.pmove_config);
            p.last_cmd_time = cmd.server_time;
            p.wire_ps.command_time = p.pm_ps.command_time;
            p.wire_ps.origin = p.pm_ps.origin;
            p.wire_ps.velocity = p.pm_ps.velocity;
            p.wire_ps.viewangles = p.pm_ps.view_angles;
            p.wire_ps.viewheight = p.pm_ps.view_height;
            p.wire_ps.pm_flags = p.pm_ps.pm_flags.bits() as i32;
            return Ok(());
        }

        if !alive {
            if let Some(p) = self.players.get_mut(&client_num) {
                p.pm_ps.command_time = cmd.server_time;
                p.wire_ps.command_time = cmd.server_time;
                p.last_cmd_time = cmd.server_time;
            }
            // Wounded: jump or `+activate` taps out (no revive, respawn soon) (#137).
            if cmd.up_move > 0 || activate_pressed {
                self.tap_out(client_num, self.last_frame_time);
            }
            return Ok(());
        }

        if activate_pressed {
            let world = engine.collision_world();
            if self.mg42_activate(client_num, world) {
                // Mounted or dismounted a `misc_mg42` (S3).
            } else if self.player_seat(client_num).is_some() {
                self.exit_vehicle(client_num, world);
            } else {
                let _ = self.try_enter_nearest_vehicle(client_num, world);
            }
        }

        let raw_angles = Vec3::new(
            short2angle(cmd.angles[0] as i16),
            short2angle(cmd.angles[1] as i16),
            short2angle(cmd.angles[2] as i16),
        );
        let aim_angles = Vec3::new(
            short2angle((cmd.angles[0].wrapping_add(delta_wire[0])) as i16),
            short2angle((cmd.angles[1].wrapping_add(delta_wire[1])) as i16),
            short2angle((cmd.angles[2].wrapping_add(delta_wire[2])) as i16),
        );
        let attack_down = (cmd.buttons & buttons::BUTTON_ATTACK) != 0;
        // Weapon cooldowns and reload bars are anchored strictly to authoritative server frame
        // time (`self.last_frame_time`), never a leading client `cmd.server_time` (#73).
        let server_time = self.last_frame_time;
        let dt_ms = (cmd.server_time - prev_cmd_time).clamp(0, 200);

        let seat = self.player_seat(client_num);
        if let Some(binding) = seat {
            if let Some(p) = self.players.get_mut(&client_num) {
                p.last_aim_angles = aim_angles;
                p.last_cmd_time = cmd.server_time;
                p.pm_ps.command_time = cmd.server_time;
                p.wire_ps.command_time = cmd.server_time;
                p.wire_ps.viewangles = aim_angles;
            }
            let Some(v_idx) = self.vehicle_index(binding.vehicle_entity_num) else {
                return Ok(());
            };
            let spec = Arc::clone(&self.vehicles[v_idx].spec);
            let seat_spec = spec.seats.get(usize::from(binding.seat_index));
            let role = seat_spec.map(|s| s.role);

            match role {
                Some(SeatRole::Driver | SeatRole::DriverGunner) => {
                    // Reconcile `move_state.command_time` cleanly on driver/unoccupied handoffs
                    // so lagging drivers or seat swaps never drop inputs (#73).
                    if self.vehicles[v_idx].last_driver != Some(client_num) {
                        self.vehicles[v_idx].move_state.command_time =
                            cmd.server_time.saturating_sub(dt_ms);
                        self.vehicles[v_idx].last_driver = Some(client_num);
                    }
                    // When a gunner seat is occupied, preserve its independently stepped aim angles
                    // instead of letting `vmove_with_spec` park or double-slew the roof MG (#73).
                    let has_top_gunner = self.vehicles[v_idx].has_occupied_gunner_seat();
                    let preserved_mg_aim = has_top_gunner.then_some(Vec3::new(
                        self.vehicles[v_idx].move_state.top_mg_pitch,
                        self.vehicles[v_idx].move_state.top_mg_yaw,
                        0.0,
                    ));
                    let v_input = VehicleMoveInput {
                        server_time: cmd.server_time,
                        forward_move: cmd.forward_move,
                        right_move: cmd.right_move,
                        up_move: cmd.up_move,
                        driver_aim_angles: aim_angles,
                        has_driver: true,
                        top_gunner_aim_angles: preserved_mg_aim,
                    };
                    let ent_num = self.vehicles[v_idx].entity_num;
                    vmove_with_spec(
                        &mut self.vehicles[v_idx].move_state,
                        &v_input,
                        &spec,
                        engine.collision_world(),
                        ent_num,
                        &self.vmove_config,
                    );
                    engine.link_entity(self.vehicles[v_idx].to_linked_entity());
                    self.sync_vehicle_occupants(v_idx);

                    if attack_down && role == Some(SeatRole::DriverGunner) {
                        let world = engine.collision_world();
                        self.fire_tank_cannon(v_idx, client_num, server_time, world);
                    }
                }
                Some(SeatRole::Gunner) => {
                    // Independent Top MG aiming & firing decoupled from driver presence or
                    // driver packet arrival (#73).
                    step_top_mg_aim(
                        &mut self.vehicles[v_idx],
                        binding.seat_index,
                        aim_angles,
                        (dt_ms as f32) * 0.001,
                    );
                    if attack_down {
                        let world = engine.collision_world();
                        self.fire_tank_top_mg(v_idx, client_num, server_time, world);
                    }
                    self.sync_vehicle_occupants(v_idx);
                }
                Some(SeatRole::Passenger)
                    if attack_down && seat_spec.is_some_and(|s| s.can_fire_personal_weapon) =>
                {
                    if let Some(pose) = vehicle_seat_world_transform_with_spec(
                        &self.vehicles[v_idx].move_state,
                        &spec,
                        binding.seat_index,
                    ) {
                        let vehicle_ent = self.vehicles[v_idx].entity_num;
                        let world = engine.collision_world();
                        self.fire_passenger_weapon(
                            client_num,
                            vehicle_ent,
                            pose.eye_origin,
                            aim_angles,
                            server_time,
                            world,
                        );
                    }
                }
                _ => {}
            }
            if let Some(p) = self.players.get_mut(&client_num) {
                p.wire_ps.server_cursor_hint = HINT_NONE;
                p.wire_ps.server_cursor_hint_val = 0;
            }
            self.flush_territory_events(engine);
            return Ok(());
        }

        // Infantry movement and weapons (`bg_pmove`, bit-identical with stock ET). Pmove owns the
        // weapon state machine: `cmd.weapon` is only a request (`PM_BeginWeaponChange` refuses
        // weapons the player does not own), and switching, reloads, fire rate, ammo / clips,
        // heat and spread all advance exactly as the client predicts them.
        let mut shots: Vec<FiredShot> = Vec::new();
        let mut pliers_active = false;
        // Mounted `misc_mg42` gunners: gun arcs into `pmext` before pmove (S3).
        self.mg42_prepare_pmove(client_num, engine.collision_world());
        if let Some(player) = self.players.get_mut(&client_num) {
            player.last_aim_angles = aim_angles;
            player.last_cmd_time = cmd.server_time;
            player.pm_ps.stats[STAT_HEALTH] = player.health;
            let input = PmoveInput {
                server_time: cmd.server_time,
                angles: raw_angles,
                buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
                wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons)),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                double_tap: i32::from(cmd.double_tap),
                weapon: sanitize_weapon(i32::from(cmd.weapon)),
            };
            let old_event_sequence = player.pm_ps.event_sequence;
            let old_delta_angles = player.pm_ps.delta_angles;
            let world_adapter = CollisionWorldPmoveAdapter(engine.collision_world());
            pmove(
                &mut player.pm_ps,
                &input,
                &world_adapter,
                &self.pmove_config,
            );
            player.wire_ps.command_time = player.pm_ps.command_time;
            player.wire_ps.origin = player.pm_ps.origin;
            player.wire_ps.velocity = player.pm_ps.velocity;
            player.wire_ps.viewangles = player.pm_ps.view_angles;
            player.wire_ps.viewheight = player.pm_ps.view_height;
            player.wire_ps.ground_entity_num = player.pm_ps.ground_entity_num;
            player.wire_ps.pm_flags = player.pm_ps.pm_flags.bits() as i32;
            player.wire_ps.pm_time = player.pm_ps.pm_time;
            player.wire_ps.e_flags = player.pm_ps.eflags.bits() as i32 & !EF_VEHICLE_SEATED;
            player.wire_ps.bob_cycle = player.pm_ps.bob_cycle;
            player.wire_ps.movement_dir = player.pm_ps.movement_dir;
            player.wire_ps.leanf = player.pm_ps.leanf;
            player.wire_ps.viewlocked = player.pm_ps.viewlocked;
            if player.pm_ps.delta_angles != old_delta_angles {
                // Weapon recoil (`PM_HandleRecoil`) rewrote the view delta.
                for (dst, angle) in player
                    .wire_ps
                    .delta_angles
                    .iter_mut()
                    .zip(player.pm_ps.delta_angles.to_array())
                {
                    *dst = i32::from(angle2short(angle));
                }
            }
            sync_pmove_weapon_state(&player.pm_ps, &mut player.wire_ps, player.health);

            // New predictable events: mirror them on the entity (other clients hear / see the
            // shots, reloads, footsteps) and turn each fired shot into a server-side `FireWeapon`.
            let new_events = player
                .pm_ps
                .event_sequence
                .wrapping_sub(old_event_sequence)
                .clamp(0, MAX_PS_EVENTS as i32);
            for back in (1..=new_events).rev() {
                let seq = player.pm_ps.event_sequence.wrapping_sub(back);
                let slot = (seq as u32 as usize) & (MAX_PS_EVENTS - 1);
                let (event, parm) = (player.pm_ps.events[slot], player.pm_ps.event_parms[slot]);
                player.push_entity_event(event, parm);
                if is_fire_event(event) {
                    shots.push(FiredShot {
                        weapon: player.pm_ps.weapon,
                        event,
                        parm,
                        fuse_ms: player.pm_ps.grenade_time_left,
                    });
                }
            }
            // Binocular spotting is not a shot (it neither closes the re-equip window nor
            // breaks spawn protection).
            let attacked = shots
                .iter()
                .any(|s| (s.event != EV_FIRE_WEAPON || s.parm != 1) && s.weapon != WP_BINOCULARS);
            if attacked {
                player.fired_since_spawn = true;
                player.wire_ps.powerups[PW_INVULNERABLE] = 0;
            }
            // `fire_grenade` takes the cooked fuse (`grenadeTimeLeft = 0`).
            if shots.iter().any(|s| s.fuse_ms > 0) {
                player.pm_ps.grenade_time_left = 0;
                player.wire_ps.grenade_time_left = 0;
            }
            let weaponstate = player.pm_ps.weaponstate;
            pliers_active = attack_down
                && player.pm_ps.weapon == WP_PLIERS
                && (weaponstate == WeaponState::Ready as i32
                    || weaponstate == WeaponState::Firing as i32);
        }
        // Mounted `misc_mg42`: stay behind the gun and fire its rounds (S3).
        self.mg42_after_pmove(client_num, server_time, engine.collision_world());

        // Engineer pliers / wrench repair while `+attack` is held with `WP_PLIERS` up (#73, #53).
        if pliers_active && dt_ms > 0 {
            let dt_secs = (dt_ms as f32) * 0.001;
            let world = engine.collision_world();
            let _ = self.repair_nearest_vehicle(client_num, dt_secs, server_time, world);
            // Construct / rebuild map objectives (S2).
            self.objectives_pliers(client_num, dt_ms, server_time);
            if self
                .players
                .get(&client_num)
                .is_some_and(|p| p.player_class == PC_ENGINEER)
            {
                self.pending_territory_events
                    .push(format!("pliers:{client_num}:{dt_secs:.4}"));
            }
        }

        // `FireWeapon` for every shot pmove fired this command (per-weapon damage / spread /
        // range, antilag hitscan, friendly fire blocked; explosives emit their blast cue).
        for shot in shots {
            let world = engine.collision_world();
            self.fire_infantry_weapon(client_num, shot, server_time, world);
        }
        {
            let world = engine.collision_world();
            self.update_player_cursor_hint(client_num, world);
            self.apply_objective_cursor_hint(client_num);
            self.mg42_cursor_hint(client_num, world);
        }
        self.flush_territory_events(engine);

        Ok(())
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let dt_ms = (level_time - self.last_frame_time).clamp(0, 200);
        let dt_secs = (dt_ms as f32) * 0.001;
        self.last_frame_time = level_time;
        self.sound_events.clear();
        self.sync_all_territory_clients_from_bridge(engine);
        self.sync_vehicle_pads(level_time, engine);

        // Respawn dead players once their respawn timer expires.
        let to_respawn: Vec<i32> = self
            .players
            .iter()
            .filter(|(_, p)| p.health <= 0 && p.respawn_at_ms > 0 && level_time >= p.respawn_at_ms)
            .map(|(&cid, _)| cid)
            .collect();
        for cid in to_respawn {
            self.respawn_player(cid, level_time);
        }

        for idx in 0..self.vehicles.len() {
            // Reset one-tick muzzle flash cues after previous snapshot emission.
            self.vehicles[idx].cannon_fired_this_tick = false;
            self.vehicles[idx].mg_fired_this_tick = false;

            // Respawn destroyed wrecks once their timer expires and the spawn pad is clear (#73).
            if self.vehicles[idx].is_destroyed() {
                if self.vehicles[idx].respawn_at_ms > 0
                    && level_time >= self.vehicles[idx].respawn_at_ms
                {
                    // Gated pads (`team "owner"`, `region_id`, `objective_id`) may be disabled:
                    // the wreck then leaves the world until the pad allows a respawn (S1).
                    match self.pad_respawn_team(idx, level_time) {
                        Some(team) if self.is_vehicle_spawn_pad_clear(idx, level_time) => {
                            self.vehicles[idx].respawn_as(level_time, team);
                            settle_vehicle_on_ground(
                                &mut self.vehicles[idx],
                                engine.collision_world(),
                            );
                            engine.link_entity(self.vehicles[idx].to_linked_entity());
                        }
                        Some(_) => {}
                        None if !self.vehicles[idx].dormant => {
                            let at = self.vehicles[idx].respawn_at_ms;
                            self.despawn_vehicle_to_pad(idx, at, engine);
                        }
                        None => {}
                    }
                }
                continue;
            }

            // Cool down top-mounted MG heat and clear overheat lockout once cooled below 50%.
            let spec = Arc::clone(&self.vehicles[idx].spec);
            if spec.top_mg_cool_per_sec > 0.0 && self.vehicles[idx].top_mg_heat > 0.0 {
                self.vehicles[idx].top_mg_heat =
                    (self.vehicles[idx].top_mg_heat - spec.top_mg_cool_per_sec * dt_secs).max(0.0);
                if self.vehicles[idx].top_mg_overheated && self.vehicles[idx].top_mg_heat <= 128.0 {
                    self.vehicles[idx].top_mg_overheated = false;
                }
            }

            // Advance unoccupied vehicles so they brake/coast cleanly onto terrain, skipping
            // `vmove_with_spec` + `link_entity` when already stationary and grounded (#79).
            if self.vehicles[idx].occupants[0].is_none()
                && level_time > self.vehicles[idx].move_state.command_time
            {
                if self.vehicles[idx].can_sleep() {
                    self.vehicles[idx].move_state.command_time = level_time;
                } else {
                    let has_top_gunner = self.vehicles[idx].has_occupied_gunner_seat();
                    let preserved_mg_aim = has_top_gunner.then_some(Vec3::new(
                        self.vehicles[idx].move_state.top_mg_pitch,
                        self.vehicles[idx].move_state.top_mg_yaw,
                        0.0,
                    ));
                    let idle_input = VehicleMoveInput {
                        server_time: level_time,
                        forward_move: 0,
                        right_move: 0,
                        up_move: 0,
                        driver_aim_angles: Vec3::ZERO,
                        has_driver: false,
                        top_gunner_aim_angles: preserved_mg_aim,
                    };
                    let ent_num = self.vehicles[idx].entity_num;
                    vmove_with_spec(
                        &mut self.vehicles[idx].move_state,
                        &idle_input,
                        &spec,
                        engine.collision_world(),
                        ent_num,
                        &self.vmove_config,
                    );
                    engine.link_entity(self.vehicles[idx].to_linked_entity());
                }
            }

            if self.vehicles[idx].move_state.velocity.length_squared() > 16.0 {
                self.sound_events.push(VehicleSoundEvent {
                    vehicle_entity_num: self.vehicles[idx].entity_num,
                    kind: VehicleSoundKind::Engine,
                    origin: self.vehicles[idx].move_state.origin,
                    server_time_ms: level_time,
                });
            }

            self.vehicles[idx].record_antilag_sample(level_time);

            if self.vehicles[idx].has_any_occupant() {
                self.sync_vehicle_occupants(idx);
            }
        }

        // Missiles, charges, packs and fire support against the moved hulls, then regeneration
        // and spawn-protection upkeep (#137).
        self.run_ordnance(level_time, engine.collision_world());
        self.mg42_run_frame(level_time, dt_ms, engine.collision_world());
        self.tick_player_upkeep(level_time);

        // Objectives: ownership, announcements, colliders, cabinets, spawn gates, radar (S2).
        self.objectives_frame(level_time, engine);

        self.votes.tick(level_time, self.players.len(), engine);
        self.flush_territory_events(engine);
        Ok(())
    }

    fn console_command(&mut self, _engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        Ok(false)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        self.players
            .get(&client_num)
            .map(|p| p.wire_ps.clone())
            .unwrap_or_else(|| PlayerState {
                client_num,
                ..Default::default()
            })
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        let mut ents = Vec::with_capacity(self.players.len() + self.vehicles.len());
        for (&client_num, player) in &self.players {
            if !player.spectator {
                ents.push(self.player_entity_state(client_num, player));
            }
        }
        for vehicle in self.vehicles.iter().filter(|v| v.is_present()) {
            ents.push(vehicle.to_entity_state(self.last_frame_time));
        }
        ents.extend(self.ordnance_entities().into_iter().map(|(es, _, _)| es));
        ents.extend(self.mg42_entity_states());
        ents.extend(self.objective_entities().into_iter().map(|(es, _, _)| es));
        ents.sort_by_key(|e| e.number);
        ents
    }

    fn set_client_ping(&mut self, client_num: i32, ping_ms: i32) {
        if let Some(player) = self.players.get_mut(&client_num) {
            player.ping_ms = ping_ms.max(0);
        }
    }

    fn tracked_entities(&self) -> Vec<TrackedEntity> {
        Self::tracked_entities(self, self.last_frame_time)
    }

    fn last_sound_events(&self) -> Vec<VehicleSoundEvent> {
        self.sound_events.clone()
    }

    fn drain_combat_events(&mut self) -> Vec<HostCombatEvent> {
        std::mem::take(&mut self.combat_events)
    }

    fn bounds_vehicle_observations(&self) -> Vec<BoundsVehicleObservation> {
        self.vehicles
            .iter()
            .map(|v| BoundsVehicleObservation {
                vehicle_id: v.entity_num,
                origin: v.move_state.origin,
                active: !v.is_destroyed(),
                occupant_clients: v.occupants.iter().flatten().copied().collect(),
            })
            .collect()
    }

    fn enforce_out_of_bounds_kill(
        &mut self,
        client_num: i32,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        if !self.players.contains_key(&client_num) {
            return false;
        }
        self.kill_player(client_num, level_time, engine.collision_world());
        self.flush_territory_events(engine);
        true
    }

    fn enforce_out_of_bounds_vehicle(
        &mut self,
        vehicle_id: i32,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let Some(v_idx) = self.vehicle_index(vehicle_id) else {
            return false;
        };
        if self.vehicles[v_idx].is_destroyed() {
            return false;
        }
        let lethal_damage = self.vehicles[v_idx].health.max(1);
        let destroyed = self.damage_vehicle(
            vehicle_id,
            lethal_damage,
            level_time,
            engine.collision_world(),
        );
        self.flush_territory_events(engine);
        destroyed
    }

    fn bot_vehicle_snapshots(
        &self,
        is_human_client: &dyn Fn(i32) -> bool,
    ) -> Vec<crate::bots::BotVehicleSnapshot> {
        let now = self.last_frame_time;
        let player_teams: HashMap<i32, EntityTeam> = self
            .players
            .iter()
            .filter(|(_, p)| !p.spectator)
            .map(|(&cid, p)| (cid, p.team))
            .collect();
        self.vehicles
            .iter()
            .filter(|v| v.is_present())
            .map(|v| {
                let seats = v
                    .occupants
                    .iter()
                    .take(v.spec.seats.len())
                    .map(|occ| {
                        occ.map(|client_num| crate::bots::VehicleSeatOccupant {
                            client_num,
                            is_human: is_human_client(client_num),
                        })
                    })
                    .collect();
                let origin = v.move_state.origin;
                let incoming_hazard = self.ordnance.strikes.iter().any(|s| {
                    let r = s.spec.splash_radius.max(320.0);
                    s.origin.distance_squared(origin) <= r * r
                }) || self.ordnance.live.iter().any(|o| {
                    matches!(
                        o.spec.kind,
                        OrdnanceKind::SmokeMarker | OrdnanceKind::Satchel | OrdnanceKind::Dynamite
                    ) && o.origin.distance_squared(origin) <= 320.0 * 320.0
                });
                crate::bots::BotVehicleSnapshot {
                    entity_num: v.entity_num,
                    vehicle_type: v.move_state.vehicle_type,
                    def_id: v.def_id,
                    spec: Arc::clone(&v.spec),
                    team: v.effective_team(&player_teams),
                    move_state: v.move_state.clone(),
                    health: v.health,
                    max_health: v.spec.max_health,
                    seats,
                    main_cannon_ready: now >= v.cannon_ready_time,
                    top_mg_heat: v.top_mg_heat.round().clamp(0.0, 255.0) as u8,
                    top_mg_overheated: v.top_mg_overheated,
                    incoming_hazard,
                }
            })
            .collect()
    }

    fn bot_smoke_clouds(&self) -> Vec<crate::bots::SmokeCloud> {
        let now = self.last_frame_time;
        self.ordnance
            .live
            .iter()
            .filter(|o| o.spec.kind == OrdnanceKind::SmokeBomb)
            .filter_map(|o| {
                let radius = o.smoke_radius(now);
                (radius > 0).then_some(crate::bots::SmokeCloud {
                    center: o.origin,
                    radius: radius as f32,
                })
            })
            .collect()
    }

    fn bot_world_hazards(&self) -> Vec<crate::bots::WorldHazard> {
        let now = self.last_frame_time;
        let mut out = Vec::with_capacity(self.ordnance.live.len() + self.ordnance.strikes.len());
        for o in &self.ordnance.live {
            let kind = match o.spec.kind {
                OrdnanceKind::Grenade => crate::bots::HazardKind::LiveGrenade,
                OrdnanceKind::SmokeMarker => crate::bots::HazardKind::AirstrikeMarker,
                OrdnanceKind::Dynamite if o.armed => crate::bots::HazardKind::ArmedDynamite,
                OrdnanceKind::Satchel => crate::bots::HazardKind::ArmedSatchel,
                OrdnanceKind::Landmine if o.triggered => crate::bots::HazardKind::TriggeredLandmine,
                _ => continue,
            };
            let fuse_remaining_ms = o.fuse_at_ms.map(|f| f.saturating_sub(now).max(0) as u32);
            out.push(crate::bots::WorldHazard {
                kind,
                origin: o.origin,
                radius: o.spec.splash_radius,
                fuse_remaining_ms,
            });
        }
        for s in &self.ordnance.strikes {
            out.push(crate::bots::WorldHazard {
                kind: crate::bots::HazardKind::AirstrikeMarker,
                origin: s.origin,
                radius: s.spec.splash_radius,
                fuse_remaining_ms: Some(s.at_ms.saturating_sub(now).max(0) as u32),
            });
        }
        out
    }

    fn bot_world_pickups(&self) -> Vec<crate::bots::WorldPickup> {
        self.ordnance
            .packs
            .iter()
            .map(|p| crate::bots::WorldPickup {
                entity_num: p.entity_num,
                kind: match p.kind {
                    PackKind::Health => crate::bots::PickupKind::Medpack,
                    PackKind::Ammo => crate::bots::PickupKind::AmmoPack,
                },
                origin: p.origin,
                available: true,
                remaining_charges: 1,
            })
            .collect()
    }

    fn bot_player_seat(&self, client_num: i32) -> Option<PlayerVehicleSeat> {
        self.player_seat(client_num)
    }

    fn bot_team_active_landmines(&self, team: EntityTeam) -> usize {
        self.ordnance
            .live
            .iter()
            .filter(|o| o.spec.kind == OrdnanceKind::Landmine && o.team == team)
            .count()
    }

    fn bot_map_objectives(&self) -> Vec<crate::objectives::BotMapObjective> {
        self.objectives.bot_targets()
    }

    fn bot_armed_dynamite(&self) -> Vec<crate::bots::ArmedDynamite> {
        let now = self.last_frame_time;
        self.ordnance
            .live
            .iter()
            .filter(|o| o.spec.kind == OrdnanceKind::Dynamite && o.armed)
            .map(|o| crate::bots::ArmedDynamite {
                goal_id: crate::bots::blackboard_goal_id(&format!("dyna:{}", o.entity_num)),
                planter_team: crate::bots::BotTeam::from_entity_team(o.team),
                pos: o.origin,
                fuse_remaining_ms: o
                    .fuse_at_ms
                    .map_or(30_000, |f| f.saturating_sub(now).max(0) as u32),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use etgold_bsp::{
        EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwHeightfieldTile,
        EgwHeightfieldTileData, EgwManifest, EgwSunLight,
    };
    use etgold_net::{
        CS_PLAYERS_EXT, UserCmd, angle2short, decode_entity_vehicle_def_id,
        decode_entity_vehicle_seat, decode_player_vehicle_seat,
    };
    use etgold_physics::bg_classes::{
        WP_DYNAMITE, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43_SCOPE as BG_WP_K43_SCOPE,
        WP_M7, WP_MEDIC_SYRINGE, WP_PANZERFAUST, WP_SATCHEL,
    };
    use etgold_physics::{
        ENTITYNUM_WORLD, EgwCollisionWorld, EgwHeightfieldData, STAT_PLAYER_CLASS,
        format_vehicle_def_hash, owns_weapon,
    };

    use super::*;
    use crate::interest::{
        ClientInterestState, DEFAULT_CELL_SIZE, DEFAULT_SNAPSHOT_MTU_BUDGET, ObserverView,
        SpatialGrid, select_entities_for_observer,
    };

    /// Ordnance, class-ability, spawn-protection and hull-reach tests (#137).
    mod ordnance_flow;

    struct TestBridge {
        world: Box<dyn CollisionWorld>,
        now_ms: i32,
        cmds: HashMap<i32, UserCmd>,
        argv: Vec<String>,
        configstrings: HashMap<u16, String>,
        server_commands: Vec<(i32, String)>,
        territory_sync: HashMap<i32, String>,
        territory_events: Vec<String>,
        link_entity_calls: usize,
        vfs_files: BTreeMap<String, Vec<u8>>,
        open_files: HashMap<i32, (Vec<u8>, usize)>,
        next_file_handle: i32,
    }

    impl TestBridge {
        fn new(world: EgwCollisionWorld) -> Self {
            Self {
                world: Box::new(world),
                now_ms: 0,
                cmds: HashMap::new(),
                argv: Vec::new(),
                configstrings: HashMap::new(),
                server_commands: Vec::new(),
                territory_sync: HashMap::new(),
                territory_events: Vec::new(),
                link_entity_calls: 0,
                vfs_files: BTreeMap::new(),
                open_files: HashMap::new(),
                next_file_handle: 1,
            }
        }

        fn add_vfs_file(&mut self, path: &str, contents: &[u8]) {
            self.vfs_files.insert(path.to_owned(), contents.to_vec());
        }

        fn set_argv(&mut self, args: &[&str]) {
            self.argv = args.iter().map(|s| (*s).to_owned()).collect();
        }
    }

    impl GameEngineBridge for TestBridge {
        fn print(&mut self, _text: &str) {}
        fn error(&mut self, _text: &str) {}
        fn milliseconds(&self) -> i32 {
            self.now_ms
        }
        fn cvar_set(&mut self, _name: &str, _value: &str) {}
        fn cvar_integer(&self, _name: &str) -> i32 {
            0
        }
        fn cvar_string(&self, _name: &str) -> String {
            String::new()
        }
        fn argc(&self) -> usize {
            self.argv.len()
        }
        fn argv(&self, index: usize) -> String {
            self.argv.get(index).cloned().unwrap_or_default()
        }
        fn send_console_command(&mut self, _exec_when: i32, _text: &str) {}
        fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
        fn send_server_command(&mut self, client_num: i32, text: &str) {
            self.server_commands.push((client_num, text.to_owned()));
        }
        fn set_configstring(&mut self, index: u16, value: &str) {
            self.configstrings.insert(index, value.to_owned());
        }
        fn get_configstring(&self, index: u16) -> String {
            self.configstrings.get(&index).cloned().unwrap_or_default()
        }
        fn get_userinfo(&self, _client_num: i32) -> String {
            String::new()
        }
        fn set_userinfo(&mut self, _client_num: i32, _value: &str) {}
        fn get_serverinfo(&self) -> String {
            String::new()
        }
        fn trace(
            &self,
            start: Vec3,
            end: Vec3,
            mins: Vec3,
            maxs: Vec3,
            pass_entity_num: i32,
            content_mask: u32,
            capsule: bool,
        ) -> TraceResult {
            self.world.trace_world_and_entities(
                start,
                end,
                mins,
                maxs,
                pass_entity_num,
                content_mask,
                capsule,
            )
        }
        fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32 {
            self.world
                .point_contents_world_and_entities(point, pass_entity_num)
        }
        fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
            self.world.in_pvs(p1, p2)
        }
        fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
            self.world.in_pvs_ignore_portals(p1, p2)
        }
        fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}
        fn areas_connected(&self, area1: i32, area2: i32) -> bool {
            self.world.areas_connected(area1, area2)
        }
        fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
            self.world.entities_in_box(mins, maxs, max_count)
        }
        fn get_usercmd(&self, client_num: i32) -> UserCmd {
            self.cmds.get(&client_num).copied().unwrap_or_default()
        }
        fn next_entity_token(&mut self) -> Option<String> {
            None
        }
        fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String> {
            let prefix = if dir.is_empty() {
                String::new()
            } else {
                format!("{}/", dir.trim_matches('/'))
            };
            let ext_lower = ext.trim().to_ascii_lowercase();
            self.vfs_files
                .keys()
                .filter_map(|path| {
                    let rest = path.strip_prefix(&prefix)?;
                    if rest.contains('/') {
                        return None;
                    }
                    if !ext_lower.is_empty() && !rest.to_ascii_lowercase().ends_with(&ext_lower) {
                        return None;
                    }
                    Some(rest.to_owned())
                })
                .collect()
        }
        fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
            let data = self.vfs_files.get(path)?.clone();
            let len = i32::try_from(data.len()).ok()?;
            let handle = self.next_file_handle;
            self.next_file_handle += 1;
            self.open_files.insert(handle, (data, 0));
            Some((handle, len))
        }
        fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8> {
            let Some((data, cursor)) = self.open_files.get_mut(&handle) else {
                return Vec::new();
            };
            let take = data.len().saturating_sub(*cursor).min(len);
            let start = *cursor;
            *cursor += take;
            data[start..start + take].to_vec()
        }
        fn fs_close(&mut self, handle: i32) {
            self.open_files.remove(&handle);
        }
        fn link_entity(&mut self, entity: LinkedEntity) {
            self.link_entity_calls += 1;
            self.world.link_entity(entity);
        }
        fn unlink_entity(&mut self, entity_num: i32) {
            self.world.unlink_entity(entity_num);
        }
        fn collision_world(&self) -> &dyn CollisionWorld {
            self.world.as_ref()
        }
        fn fatal_error(&self) -> Option<&str> {
            None
        }
        fn cvar_set_description(&mut self, name: &str, description: &str) {
            if name == TERRITORY_HOST_EVENT_KEY {
                self.territory_events.push(description.to_owned());
            }
        }
        fn vm_ext_get_value(&self, key: &str) -> Option<String> {
            key.strip_prefix(TERRITORY_CLIENT_SYNC_PREFIX)
                .and_then(|s| s.parse::<i32>().ok())
                .and_then(|cid| self.territory_sync.get(&cid).cloned())
        }
    }

    /// A host without spawn protection, so tests can deal damage right after spawning.
    fn test_host() -> NativeVehicleGameHost {
        let mut host = NativeVehicleGameHost::new();
        host.spawn_shield_ms = 0;
        host
    }

    fn make_solid_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
        EgwCollisionBrush {
            mins,
            maxs,
            contents: CONTENTS_SOLID,
            planes: vec![
                EgwBrushPlane {
                    normal: [1.0, 0.0, 0.0],
                    dist: maxs[0],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [-1.0, 0.0, 0.0],
                    dist: -mins[0],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 1.0, 0.0],
                    dist: maxs[1],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, -1.0, 0.0],
                    dist: -mins[1],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, 1.0],
                    dist: maxs[2],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, -1.0],
                    dist: -mins[2],
                    surface_flags: 0,
                },
            ],
        }
    }

    fn custom_test_world(
        entity_string: &str,
        brushes: Vec<EgwCollisionBrush>,
    ) -> EgwCollisionWorld {
        let res = 17u32;
        let tile = EgwHeightfieldTile {
            origin_xy: [-4096.0, -4096.0],
            tile_size: 8192.0,
            resolution: res,
            min_z: -64.0,
            max_z: 64.0,
            height_path: "maps/tank_arena/tile_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: -64.0,
            max_z: 64.0,
            samples: vec![u16::MAX / 2; (res * res) as usize],
        };
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "tank_arena".to_owned(),
            world_mins: [-4096.0, -4096.0, -64.0],
            world_maxs: [4096.0, 4096.0, 1024.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: entity_string.to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: vec![tile.clone()],
            instances: Vec::new(),
            collision_brushes: brushes,
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
    }

    fn tank_arena_test_world() -> EgwCollisionWorld {
        let entity_string = r#"
{
"classname" "team_CTF_redspawn"
"origin" "-710 0 32"
"angle" "0"
}
{
"classname" "team_CTF_bluespawn"
"origin" "710 0 32"
"angle" "180"
}
{
"classname" "vehicle_spawn"
"vehicle_type" "tank"
"team" "axis"
"origin" "-520 0 16"
"angle" "0"
"respawn_time" "2"
}
{
"classname" "vehicle_spawn"
"vehicle_type" "transport_truck"
"team" "allies"
"origin" "520 0 16"
"angle" "180"
"respawn_time" "2"
}
"#;
        custom_test_world(entity_string, Vec::new())
    }

    #[test]
    fn multi_crew_tank_truck_combat_repair_wreck_and_los_exposed_occupants() {
        let mut bridge = TestBridge::new(tank_arena_test_world());
        let mut host = test_host();
        host.init(0, 42, false, &mut bridge).expect("init");
        assert_eq!(host.vehicles().len(), 2);

        // Clients 0 & 2 -> Axis (crew the Tank); Clients 1, 3, 5 -> Allies (crew the Truck).
        for cid in [0, 2, 1, 3, 5] {
            host.client_begin(cid, &mut bridge).expect("begin");
        }

        // Board tank: client 0 -> seat 0 (driver/cannon), client 2 -> seat 1 (top MG).
        let s0 = host
            .try_enter_nearest_vehicle(0, bridge.collision_world())
            .expect("driver enters tank");
        let s2 = host
            .try_enter_nearest_vehicle(2, bridge.collision_world())
            .expect("gunner enters tank");
        assert_eq!(s0.seat_index, 0);
        assert_eq!(s2.seat_index, 1);
        assert_eq!(s0.vehicle_entity_num, s2.vehicle_entity_num);

        // Board truck: client 1 -> driver, clients 3 & 5 -> rear bed passengers.
        let t1 = host
            .try_enter_nearest_vehicle(1, bridge.collision_world())
            .expect("truck driver");
        let t3 = host
            .try_enter_nearest_vehicle(3, bridge.collision_world())
            .expect("truck pass 1");
        let t5 = host
            .try_enter_nearest_vehicle(5, bridge.collision_world())
            .expect("truck pass 2");
        assert_eq!(t1.seat_index, 0);
        assert_eq!(t3.seat_index, 1);
        assert_eq!(t5.seat_index, 2);

        // Verify PlayerState and EntityState seat bindings encode cleanly.
        assert_eq!(
            decode_player_vehicle_seat(&host.client_player_state(0)),
            Some(s0)
        );
        let snap_ents = host.snapshot_entities();
        let es2 = snap_ents
            .iter()
            .find(|e| e.number == 2)
            .expect("client 2 entity");
        assert_eq!(decode_entity_vehicle_seat(es2), Some(s2));

        // Drive the tank forward while top gunner fires independently.
        for step in 1..=20 {
            let t = step * 50;
            bridge.now_ms = t;
            bridge.cmds.insert(
                0,
                UserCmd {
                    server_time: t,
                    forward_move: 127,
                    buttons: if step == 10 {
                        buttons::BUTTON_ATTACK
                    } else {
                        0
                    },
                    angles: [0, angle2short(0.0) as i32, 0],
                    ..Default::default()
                },
            );
            bridge.cmds.insert(
                2,
                UserCmd {
                    server_time: t,
                    buttons: buttons::BUTTON_ATTACK,
                    angles: [0, angle2short(45.0) as i32, 0],
                    ..Default::default()
                },
            );
            host.client_think(0, &mut bridge).expect("driver think");
            host.client_think(2, &mut bridge).expect("gunner think");
            host.run_frame(t, &mut bridge).expect("run_frame");
        }

        let tank = host.vehicle_by_entity(s0.vehicle_entity_num).expect("tank");
        assert!(tank.move_state.origin.x > -480.0, "tank should drive east");
        assert!(tank.top_mg_heat > 0.0, "top MG firing should build heat");
        assert!(!tank.antilag_history.is_empty());

        // Visible vehicle guarantees exposed occupants (top gunner + truck bed passengers) are in LOS.
        let tracked = host.tracked_entities(1000);
        let mut grid = SpatialGrid::new(DEFAULT_CELL_SIZE);
        grid.rebuild(&tracked);
        let observer = ObserverView {
            client_num: 1,
            eye_origin: Vec3::new(520.0, 0.0, 64.0),
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 4096.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let mut istate = ClientInterestState::new();
        let (selected, visible_enemies) = select_entities_for_observer(
            bridge.collision_world(),
            &grid,
            &tracked,
            &observer,
            &mut istate,
        );
        assert!(selected.iter().any(|e| e.number == s0.vehicle_entity_num));
        assert!(
            visible_enemies.contains(&2),
            "exposed tank top gunner must be visible"
        );

        // Destroy the truck -> ejects all occupants, then respawns after 2s.
        let destroyed =
            host.damage_vehicle(t1.vehicle_entity_num, 500, 1000, bridge.collision_world());
        assert!(destroyed);
        assert!(host.player_seat(1).is_none());
        assert!(host.player_seat(3).is_none());
        assert!(host.player_seat(5).is_none());
        host.run_frame(3500, &mut bridge).expect("respawn frame");
        let truck = host
            .vehicle_by_entity(t1.vehicle_entity_num)
            .expect("truck");
        assert!(!truck.is_destroyed());
        assert_eq!(
            truck.health,
            vehicle_spec(VehicleType::TransportTruck).max_health
        );
    }

    #[test]
    fn client_begin_seeds_clocks_from_level_time_not_process_uptime() {
        let mut bridge = TestBridge::new(tank_arena_test_world());
        // Simulate a long-running server after a map change: process uptime is far ahead of
        // the freshly reset map level_time.
        bridge.now_ms = 600_000;

        let mut host = test_host();
        host.init(100, 7, false, &mut bridge).expect("init");
        host.run_frame(200, &mut bridge).expect("settle frame");
        host.client_begin(0, &mut bridge).expect("client_begin");

        let player = host.players.get(&0).expect("player 0");
        assert_eq!(player.pm_ps.command_time, 200);
        assert_eq!(player.wire_ps.command_time, 200);
        assert_eq!(player.next_personal_fire_ms, 200);
        assert_eq!(player.last_cmd_time, 200);

        let start_x = player.wire_ps.origin.x;
        for step in 1..=5 {
            let t = 200 + step * 50;
            bridge.cmds.insert(
                0,
                UserCmd {
                    server_time: t,
                    forward_move: 127,
                    angles: [0, angle2short(0.0) as i32, 0],
                    ..Default::default()
                },
            );
            host.client_think(0, &mut bridge).expect("client_think");
        }
        let moved_ps = host.client_player_state(0);
        // Native forced `pmove_fixed 1` / `pmove_msec 8` quantizes `200 + 250 = 450` up to `456`.
        assert_eq!(moved_ps.command_time, 456);
        assert!(
            moved_ps.origin.x > start_x + 1.0,
            "player must move immediately when level_time < engine.milliseconds()"
        );
    }

    #[test]
    fn antilag_hitscan_and_cannon_rewind_respects_clamp() {
        let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-660 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "140 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-520 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "allies" "origin" "0 0 16" "angle" "0" }
"#;
        let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        for cid in [0, 1, 3] {
            host.client_begin(cid, &mut bridge).expect("begin");
        }
        let s0 = host
            .try_enter_nearest_vehicle(0, bridge.collision_world())
            .expect("axis driver");
        let _s1 = host
            .try_enter_nearest_vehicle(1, bridge.collision_world())
            .expect("allies driver");
        let _s3 = host
            .try_enter_nearest_vehicle(3, bridge.collision_world())
            .expect("allies top gunner");

        // Record antilag sample at t = 100 while Allies Tank is at (0, 0, 0).
        host.vehicles[1].record_antilag_sample(100);
        let sample_100 = host.vehicles[1]
            .sample_antilag_at(200, 100)
            .expect("sample at 100");
        assert_eq!(sample_100.exposed_occupants_slice().len(), 1);
        assert_eq!(sample_100.exposed_occupants_slice()[0].0, 3);

        // Move Allies Tank far off-axis to (0, 400, 0) at t = 200 and t = 250.
        host.vehicles[1].move_state.origin = Vec3::new(0.0, 400.0, 0.0);
        bridge.link_entity(host.vehicles[1].to_linked_entity());
        host.sync_vehicle_occupants(1);
        host.vehicles[1].record_antilag_sample(200);
        host.vehicles[1].record_antilag_sample(250);
        host.last_frame_time = 200;

        // Shooter has 100 ms ping -> rewinds from 200 to 100 and hits rewound exposed gunner.
        GameHost::set_client_ping(&mut host, 0, 100);
        host.apply_hitscan_ray(
            0,
            s0.vehicle_entity_num,
            Vec3::new(-200.0, 16.0, 120.0),
            Vec3::X,
            20,
            200,
            bridge.collision_world(),
        );
        assert_eq!(host.player_health(3), Some(80));
        let events = host.drain_combat_events();
        assert!(events.iter().any(|e| e.attacker == 0
            && e.victim == 3
            && e.hit
            && !e.indirect
            && e.damage == 20));

        // Rewind clamp: at now = 500 with 500 ms ping, rewind caps at MAX_ANTILAG_REWIND_MS (250),
        // sampling t = 250 (off-axis at y = 400) rather than t = 100 -> hitscan at y = 16 misses.
        host.vehicles[1].record_antilag_sample(500);
        GameHost::set_client_ping(&mut host, 0, 500);
        host.apply_hitscan_ray(
            0,
            s0.vehicle_entity_num,
            Vec3::new(-200.0, 16.0, 120.0),
            Vec3::X,
            20,
            500,
            bridge.collision_world(),
        );
        assert_eq!(host.player_health(3), Some(80));

        // Tank 0 cannon fires a flat-trajectory projectile (`ET_MISSILE`) that flies to Allies Tank
        // at (0, 0, 0) and deals full direct main_cannon_damage on impact.
        host.vehicles[1].move_state.origin = Vec3::new(0.0, 0.0, 0.0);
        bridge.link_entity(host.vehicles[1].to_linked_entity());
        host.vehicles[0].move_state.turret_pitch = 4.0;
        let hp_before = host.vehicles[1].health;
        host.fire_tank_cannon(0, 0, 200, bridge.collision_world());
        assert_eq!(
            host.vehicles[1].health, hp_before,
            "tank cannon must launch a projectile rather than dealing instant hitscan damage"
        );
        for step in 1..=10 {
            host.run_ordnance(200 + step * 25, bridge.collision_world());
        }
        assert_eq!(
            host.vehicles[1].health,
            hp_before - vehicle_spec(VehicleType::Tank).main_cannon_damage
        );
    }

    #[test]
    fn cannon_splash_respects_los_wall_and_enclosed_tank_driver() {
        let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-440 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "110 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-300 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "allies" "origin" "0 -140 16" "angle" "0" }
"#;
        let wall = make_solid_brush([50.0, -200.0, 0.0], [70.0, 200.0, 128.0]);
        let mut bridge = TestBridge::new(custom_test_world(ents, vec![wall]));
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        for cid in [0, 1, 3, 5, 7] {
            host.client_begin(cid, &mut bridge).expect("begin");
        }
        let _ = host
            .try_enter_nearest_vehicle(0, bridge.collision_world())
            .expect("axis driver");

        // Place Allies infantry 1 behind wall and Allies infantry 3 in open air.
        if let Some(p1) = host.players.get_mut(&1) {
            p1.pm_ps.origin = Vec3::new(110.0, 0.0, 24.0);
            p1.wire_ps.origin = Vec3::new(110.0, 0.0, 24.0);
        }
        if let Some(p3) = host.players.get_mut(&3) {
            p3.pm_ps.origin = Vec3::new(40.0, 100.0, 24.0);
            p3.wire_ps.origin = Vec3::new(40.0, 100.0, 24.0);
        }
        // Place Allies 5 (driver, enclosed) & 7 (top MG, exposed) into Allies Tank at (0, -140, 0).
        for cid in [5, 7] {
            if let Some(p) = host.players.get_mut(&cid) {
                p.pm_ps.origin = Vec3::new(-40.0, -140.0, 0.0);
                p.wire_ps.origin = Vec3::new(-40.0, -140.0, 0.0);
            }
            let _ = host
                .try_enter_nearest_vehicle(cid, bridge.collision_world())
                .expect("allies tank crew");
        }

        host.vehicles[0].move_state.turret_pitch = 12.0;
        host.fire_tank_cannon(0, 0, 100, bridge.collision_world());
        for step in 1..=10 {
            host.run_ordnance(100 + step * 25, bridge.collision_world());
        }

        assert_eq!(
            host.player_health(1),
            Some(100),
            "solid wall must block cannon splash"
        );
        assert!(
            host.player_health(3).unwrap_or(100) < 100,
            "unoccluded enemy infantry must take cannon splash"
        );
        assert_eq!(
            host.player_health(5),
            Some(100),
            "enclosed Tank driver inside intact tank must be protected from splash"
        );
        assert!(
            host.player_health(7).unwrap_or(100) < 100,
            "exposed Tank top MG gunner must take cannon splash"
        );
        let events = host.drain_combat_events();
        assert!(
            events
                .iter()
                .any(|e| e.attacker == 0 && e.victim == 3 && e.hit && e.indirect)
        );
    }

    #[test]
    fn friendly_fire_blocked_for_vehicles_and_infantry() {
        let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-660 0 32" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-520 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-150 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "axis" "origin" "-150 180 16" "angle" "0" }
"#;
        let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        host.client_begin(0, &mut bridge).expect("axis 0");
        host.client_begin(2, &mut bridge).expect("axis 2");
        let _ = host
            .try_enter_nearest_vehicle(0, bridge.collision_world())
            .expect("axis 0 tank");

        host.vehicles[0].move_state.turret_pitch = 4.0;
        let friendly_tank_hp = host.vehicles[1].health;
        host.fire_tank_cannon(0, 0, 100, bridge.collision_world());
        for step in 1..=10 {
            host.run_ordnance(100 + step * 25, bridge.collision_world());
        }
        assert_eq!(
            host.vehicles[1].health, friendly_tank_hp,
            "friendly tank must not take friendly cannon damage"
        );

        let friendly_truck_hp = host.vehicles[2].health;
        host.apply_hitscan_ray(
            2,
            2,
            Vec3::new(-320.0, 180.0, 48.0),
            Vec3::X,
            40,
            100,
            bridge.collision_world(),
        );
        assert_eq!(
            host.vehicles[2].health, friendly_truck_hp,
            "friendly truck must not take friendly small-arms damage"
        );
    }

    #[test]
    fn hitscan_hits_exposed_truck_bed_passenger_past_solid_hull_and_unseated_infantry_fires() {
        let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-200 22 24" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "150 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "allies" "origin" "0 0 16" "angle" "0" }
"#;
        let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        for cid in [0, 1, 3] {
            host.client_begin(cid, &mut bridge).expect("begin");
        }
        let _ = host
            .try_enter_nearest_vehicle(1, bridge.collision_world())
            .expect("truck driver");
        let s3 = host
            .try_enter_nearest_vehicle(3, bridge.collision_world())
            .expect("truck bed passenger");
        assert_eq!(s3.seat_index, 1);

        // Unseated Axis infantry (client 0, soldier with the spawn MP40) shoots straight through
        // the open rear truck bed AABB; pmove fires one MP40 round for the 50 ms command.
        host.bullet_spread = false;
        assert_eq!(host.client_player_state(0).weapon, WP_MP40);
        bridge.cmds.insert(
            0,
            UserCmd {
                server_time: 50,
                buttons: buttons::BUTTON_ATTACK,
                weapon: WP_MP40 as u8,
                angles: [0, 0, 0],
                ..Default::default()
            },
        );
        host.client_think(0, &mut bridge).expect("infantry shoot");
        let events = host.drain_combat_events();
        let hit = events
            .iter()
            .find(|e| e.attacker == 0 && e.victim == 3 && e.hit && !e.indirect)
            .expect("unseated infantry weapon must hit exposed truck bed passenger past hull");
        // MP40: 18 per body hit, head shots at least 50.
        assert!(
            hit.damage == 18 || (hit.headshot && hit.damage == 50),
            "{hit:?}"
        );
        assert_eq!(host.player_health(3), Some(100 - hit.damage));
        assert_eq!(host.client_player_state(0).ammoclip[WP_MP40 as usize], 29);
    }

    #[test]
    fn top_mg_steps_without_driver_packets_clock_reconciles_and_cooldowns_use_server_time() {
        let mut bridge = TestBridge::new(tank_arena_test_world());
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        for cid in [0, 2, 4] {
            host.client_begin(cid, &mut bridge).expect("begin");
        }
        let s0 = host
            .try_enter_nearest_vehicle(0, bridge.collision_world())
            .expect("driver");
        let _s2 = host
            .try_enter_nearest_vehicle(2, bridge.collision_world())
            .expect("gunner");

        // Driver (client 0) is seated and sends ZERO packets while gunner aims 90 deg left.
        for step in 1..=5 {
            let t = step * 50;
            bridge.cmds.insert(
                2,
                UserCmd {
                    server_time: t,
                    angles: [0, angle2short(90.0) as i32, 0],
                    ..Default::default()
                },
            );
            host.client_think(2, &mut bridge).expect("gunner think");
        }
        let tank = host.vehicle_by_entity(s0.vehicle_entity_num).expect("tank");
        assert!(
            tank.move_state.top_mg_yaw > 30.0,
            "top MG must slew independently even while driver sends no packets"
        );

        // Fire top MG at server_time = 0 -> heat copies ONLY to gunner, never driver.
        bridge.cmds.insert(
            2,
            UserCmd {
                server_time: 300,
                buttons: buttons::BUTTON_ATTACK,
                angles: [0, angle2short(90.0) as i32, 0],
                ..Default::default()
            },
        );
        host.client_think(2, &mut bridge).expect("gunner fire 1");
        let heat_after_1 = host.client_player_state(2).cur_weap_heat;
        assert!(heat_after_1 > 0);
        assert_eq!(host.client_player_state(0).cur_weap_heat, 0);

        // Leading client clock (`server_time = 50_000`) while `last_frame_time = 50` must NOT
        // bypass top MG fire interval (`95 ms`).
        host.last_frame_time = 50;
        bridge.cmds.insert(
            2,
            UserCmd {
                server_time: 50_000,
                buttons: buttons::BUTTON_ATTACK,
                angles: [0, angle2short(90.0) as i32, 0],
                ..Default::default()
            },
        );
        host.client_think(2, &mut bridge)
            .expect("gunner fire spoofed");
        assert_eq!(
            host.client_player_state(2).cur_weap_heat,
            heat_after_1,
            "spoofed leading cmd.server_time must not fire early"
        );

        // Exiting clears `cur_weap_heat`.
        assert!(host.exit_vehicle(2, bridge.collision_world()));
        assert_eq!(host.client_player_state(2).cur_weap_heat, 0);

        // Driver swap + lagging client clock reconciliation: unoccupied frame advances vehicle
        // `command_time` to 2000, then lagging driver (cmd_time = 1900) boards and drives.
        assert!(host.exit_vehicle(0, bridge.collision_world()));
        host.run_frame(2000, &mut bridge).expect("unoccupied frame");
        if let Some(p4) = host.players.get_mut(&4) {
            p4.last_cmd_time = 1850;
        }
        let _ = host
            .try_enter_nearest_vehicle(4, bridge.collision_world())
            .expect("new driver enters");
        let start_x = host
            .vehicle_by_entity(s0.vehicle_entity_num)
            .expect("tank")
            .move_state
            .origin
            .x;
        bridge.cmds.insert(
            4,
            UserCmd {
                server_time: 1900,
                forward_move: 127,
                angles: [0, 0, 0],
                ..Default::default()
            },
        );
        host.client_think(4, &mut bridge)
            .expect("lagging driver think");
        let tank = host.vehicle_by_entity(s0.vehicle_entity_num).expect("tank");
        assert!(
            tank.move_state.origin.x > start_x && tank.move_state.velocity.x > 5.0,
            "lagging driver must advance vehicle immediately after unoccupied/driver swap"
        );
    }

    #[test]
    fn enter_repair_los_engineer_ceiling_exit_wreck_lethality_pad_chat_and_team_cooldown() {
        let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-520 160 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "660 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "-520 0 16" "angle" "0" "respawn_time" "1" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "allies" "origin" "520 0 16" "angle" "180" "respawn_time" "1" }
"#;
        // Wall along the tank's left flank (hull `y` = ±70) between it and the Axis spawn, and a
        // ceiling just above the room a player needs standing on the tank roof (`z` 104 + 74).
        let wall = make_solid_brush([-640.0, 90.0, 0.0], [-400.0, 110.0, 128.0]);
        let ceiling = make_solid_brush([-700.0, -120.0, 200.0], [-340.0, 120.0, 230.0]);
        let mut bridge = TestBridge::new(custom_test_world(ents, vec![wall, ceiling]));
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        for cid in [0, 1, 2] {
            host.client_begin(cid, &mut bridge).expect("begin");
        }

        // Solid wall blocks boarding from (-520, 160, 32).
        assert!(
            host.try_enter_nearest_vehicle(0, bridge.collision_world())
                .is_none(),
            "solid wall must block vehicle entry"
        );

        // Damage Axis tank; non-engineer at open spot (-520, -140, 24) cannot repair.
        host.vehicles[0].health = 500;
        if let Some(p0) = host.players.get_mut(&0) {
            p0.pm_ps.origin = Vec3::new(-520.0, -140.0, 24.0);
            p0.wire_ps.origin = Vec3::new(-520.0, -140.0, 24.0);
        }
        assert!(
            host.repair_nearest_vehicle(0, 1.0, 100, bridge.collision_world())
                .is_none(),
            "non-engineer must not repair vehicles"
        );

        // Switch client 0 to Engineer (the first pick re-equips in place, with pliers): still
        // blocked behind wall, succeeds with clear LOS.
        bridge.set_argv(&["class", "engineer"]);
        host.client_command(0, &mut bridge).expect("class cmd");
        assert_eq!(host.player_class(0), Some(PC_ENGINEER));
        assert!(owns_weapon(host.client_player_state(0).weapons, WP_PLIERS));
        if let Some(p0) = host.players.get_mut(&0) {
            p0.pm_ps.origin = Vec3::new(-520.0, 160.0, 24.0);
            p0.wire_ps.origin = Vec3::new(-520.0, 160.0, 24.0);
        }
        assert!(
            host.repair_nearest_vehicle(0, 1.0, 100, bridge.collision_world())
                .is_none(),
            "solid wall must block vehicle repair"
        );
        if let Some(p0) = host.players.get_mut(&0) {
            p0.pm_ps.origin = Vec3::new(-520.0, -140.0, 24.0);
            p0.wire_ps.origin = Vec3::new(-520.0, -140.0, 24.0);
        }
        let repaired = host
            .repair_nearest_vehicle(0, 1.0, 100, bridge.collision_world())
            .expect("engineer with clear LOS repairs");
        assert!(repaired > 500);

        // Last-resort exit stands on the tank roof: below the z = 200 ceiling and never inside
        // the tank's oriented hull (#87).
        let fallback_pos =
            ceiling_checked_exit_fallback(&host.vehicles[0], 0, bridge.collision_world());
        assert!(
            fallback_pos.z + STAND_MAXS.z <= 200.5,
            "exit fallback must not clip into ceiling: z={}, maxs.z={}",
            fallback_pos.z,
            STAND_MAXS.z
        );
        let tank_state = &host.vehicles[0].move_state;
        let tank_spec = vehicle_spec(tank_state.vehicle_type);
        let in_hull = etgold_physics::trace_oriented_box(
            fallback_pos,
            fallback_pos,
            STAND_MINS,
            STAND_MAXS,
            tank_state.origin,
            tank_state.hull_angles,
            tank_spec.hull_mins,
            tank_spec.hull_maxs,
            CONTENTS_SOLID,
            false,
        );
        assert!(
            !in_hull.start_solid,
            "exit fallback {fallback_pos:?} inside the hull"
        );

        // Wreck lethality: low-HP occupant (40 HP) dies cleanly instead of clamping to 1 HP.
        let truck_seat = host
            .try_enter_nearest_vehicle(1, bridge.collision_world())
            .expect("allies enters truck");
        if let Some(p1) = host.players.get_mut(&1) {
            p1.health = 40;
            p1.wire_ps.stats[STAT_HEALTH] = 40;
        }
        assert!(host.damage_vehicle(
            truck_seat.vehicle_entity_num,
            500,
            100,
            bridge.collision_world()
        ));
        assert_eq!(host.player_health(1), Some(0));
        assert_eq!(host.client_player_state(1).pm_type, PmType::Dead as i32);

        // Spawn-pad occupancy blocks truck respawn while a living player stands on the pad.
        if let Some(p2) = host.players.get_mut(&2) {
            p2.pm_ps.origin = Vec3::new(520.0, 0.0, 24.0);
            p2.wire_ps.origin = Vec3::new(520.0, 0.0, 24.0);
        }
        host.run_frame(2000, &mut bridge).expect("blocked respawn");
        assert!(
            host.vehicle_by_entity(truck_seat.vehicle_entity_num)
                .expect("truck")
                .is_destroyed(),
            "occupied spawn pad must defer vehicle respawn"
        );
        if let Some(p2) = host.players.get_mut(&2) {
            p2.pm_ps.origin = Vec3::new(800.0, 0.0, 0.0);
            p2.wire_ps.origin = Vec3::new(800.0, 0.0, 0.0);
        }
        host.run_frame(2050, &mut bridge).expect("clear respawn");
        assert!(
            !host
                .vehicle_by_entity(truck_seat.vehicle_entity_num)
                .expect("truck")
                .is_destroyed(),
            "vehicle must respawn once spawn pad clears"
        );

        // `say` broadcasts to -1; `say_team` sends only to Axis teammates (clients 0 & 2, not 1).
        bridge.server_commands.clear();
        bridge.set_argv(&["say", "hello", "arena"]);
        host.client_command(0, &mut bridge).expect("say");
        assert!(
            bridge
                .server_commands
                .iter()
                .any(|(dst, line)| *dst == -1 && line.contains("chat \"Player0: hello arena\""))
        );

        bridge.server_commands.clear();
        bridge.set_argv(&["say_team", "push", "east"]);
        host.client_command(0, &mut bridge).expect("say_team");
        assert!(
            bridge
                .server_commands
                .iter()
                .any(|(dst, line)| *dst == 2 && line.contains("tchat \"Player0: push east\""))
        );
        assert!(
            !bridge.server_commands.iter().any(|(dst, _)| *dst == 1),
            "say_team must not leak to opposing team"
        );

        // Team-switch cooldown + no same-team self-heal.
        if let Some(p0) = host.players.get_mut(&0) {
            p0.health = 50;
            p0.wire_ps.stats[STAT_HEALTH] = 50;
        }
        bridge.set_argv(&["team", "axis"]);
        host.client_command(0, &mut bridge).expect("same team");
        assert_eq!(host.player_health(0), Some(50));

        host.last_frame_time = 2050;
        bridge.set_argv(&["team", "allies"]);
        host.client_command(0, &mut bridge).expect("switch allies");
        assert_eq!(host.players.get(&0).expect("p0").team, EntityTeam::Allies);

        host.last_frame_time = 3000;
        bridge.set_argv(&["team", "axis"]);
        host.client_command(0, &mut bridge)
            .expect("cooldown blocked");
        assert_eq!(
            host.players.get(&0).expect("p0").team,
            EntityTeam::Allies,
            "team switch must be rate-limited by cooldown"
        );

        host.last_frame_time = 2050 + TEAM_SWITCH_COOLDOWN_MS;
        bridge.set_argv(&["team", "axis"]);
        host.client_command(0, &mut bridge)
            .expect("cooldown elapsed");
        assert_eq!(host.players.get(&0).expect("p0").team, EntityTeam::Axis);
    }

    #[test]
    fn o1_lookup_sleep_gate_cs_players_ext_and_gamehost_trait_hooks() {
        let mut bridge = TestBridge::new(tank_arena_test_world());
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");

        // O(1) lookup handles valid slots, out-of-range, negative, and ENTITYNUM_WORLD/NONE.
        assert!(host.vehicle_by_entity(VEHICLE_ENTITY_BASE).is_some());
        assert!(host.vehicle_by_entity(VEHICLE_ENTITY_BASE + 1).is_some());
        assert!(host.vehicle_by_entity(VEHICLE_ENTITY_BASE - 1).is_none());
        assert!(host.vehicle_by_entity(VEHICLE_ENTITY_BASE + 2).is_none());
        assert!(host.vehicle_by_entity(-1).is_none());
        assert!(host.vehicle_by_entity(ENTITYNUM_WORLD).is_none());
        assert!(host.vehicle_by_entity(ENTITYNUM_NONE).is_none());

        // Sleep gate: stationary unoccupied grounded vehicles skip `vmove` + `link_entity`.
        let links_after_init = bridge.link_entity_calls;
        assert_eq!(links_after_init, 2);
        for step in 1..=10 {
            host.run_frame(step * 50, &mut bridge).expect("idle frame");
        }
        assert_eq!(
            bridge.link_entity_calls, links_after_init,
            "stationary unoccupied vehicles must sleep and skip link_entity"
        );

        // `#70`: slots 64..127 write to `CS_PLAYERS_EXT` (960..1024), never `CS_PLAYERS + 64`.
        host.client_begin(64, &mut bridge).expect("slot 64");
        host.client_begin(127, &mut bridge).expect("slot 127");
        assert!(!bridge.get_configstring(CS_PLAYERS_EXT).is_empty());
        assert!(!bridge.get_configstring(CS_PLAYERS_EXT + 63).is_empty());
        assert!(bridge.get_configstring(689 + 64).is_empty());
        host.client_disconnect(64, &mut bridge)
            .expect("disconnect 64");
        assert!(bridge.get_configstring(CS_PLAYERS_EXT).is_empty());

        // `#71` & `#81`: `GameHost` trait overrides return tracked entities, sound events, and
        // drained combat events through `&mut dyn GameHost`.
        host.client_begin(0, &mut bridge).expect("client 0");
        let _ = host
            .try_enter_nearest_vehicle(0, bridge.collision_world())
            .expect("enter tank");
        host.vehicles[0].move_state.turret_pitch = 12.0;
        host.fire_tank_cannon(0, 0, 500, bridge.collision_world());
        for step in 1..=12 {
            host.run_ordnance(500 + step * 25, bridge.collision_world());
        }
        let dyn_host: &mut dyn GameHost = &mut host;
        assert!(
            dyn_host
                .tracked_entities()
                .iter()
                .any(|e| e.state.number == VEHICLE_ENTITY_BASE)
        );
        assert!(
            dyn_host
                .last_sound_events()
                .iter()
                .any(|s| s.kind == VehicleSoundKind::MainCannonFire)
        );
        let drained = dyn_host.drain_combat_events();
        assert!(!drained.is_empty());
        assert!(dyn_host.drain_combat_events().is_empty());
    }

    #[test]
    fn territory_preferred_spawn_rally_consumption_and_cutoff_resupply_blocking() {
        let mut bridge = TestBridge::new(tank_arena_test_world());
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        host.client_begin(0, &mut bridge).expect("client 0");

        // Preferred rally spawn overrides default map spawn on respawn and emits `rally_consumed`.
        let rally_origin = Vec3::new(128.0, -256.0, 40.0);
        host.set_preferred_spawn(0, Some((rally_origin, 90.0)), true);
        host.kill_player(0, 100, bridge.collision_world());
        host.run_frame(100 + PLAYER_RESPAWN_DELAY_MS, &mut bridge)
            .expect("respawn at rally");
        let ps = host.client_player_state(0);
        assert_eq!(ps.origin, rally_origin);
        assert_eq!(ps.viewangles.y, 90.0);
        assert!(
            bridge
                .territory_events
                .iter()
                .any(|ev| ev == "player_died:0")
        );
        assert!(
            bridge
                .territory_events
                .iter()
                .any(|ev| ev == "rally_consumed:0")
        );

        // Cut-off (`supplied == false`) blocks both direct `resupply_player` and `resupply` cmd.
        // Resupply tops up the held weapon's reserve (the respawn loadout's MP40, slot 3).
        let mp40 = WP_MP40 as usize;
        assert_eq!(host.client_player_state(0).weapon, WP_MP40);
        if let Some(p0) = host.players.get_mut(&0) {
            p0.health = 50;
            p0.wire_ps.stats[STAT_HEALTH] = 50;
            p0.wire_ps.ammo[mp40] = 20;
            p0.pm_ps.ammo[mp40] = 20;
        }
        host.set_client_supplied(0, false);
        assert!(!host.resupply_player(0, 25, 30));
        bridge.server_commands.clear();
        bridge.set_argv(&["resupply"]);
        host.client_command(0, &mut bridge)
            .expect("resupply blocked");
        assert_eq!(host.player_health(0), Some(50));
        assert_eq!(host.client_player_state(0).ammo[mp40], 20);
        assert!(
            bridge
                .server_commands
                .iter()
                .any(|(dst, cmd)| *dst == 0 && cmd.contains("cut off from HQ"))
        );

        // Reconnecting (`supplied == true`) restores health & ammo resupply.
        host.set_client_supplied(0, true);
        assert!(host.resupply_player(0, 25, 30));
        assert_eq!(host.player_health(0), Some(75));
        assert_eq!(host.client_player_state(0).ammo[mp40], 50);
        // Capped at the MP40's `maxAmmo` (90).
        assert!(host.resupply_player(0, 0, 500));
        assert_eq!(host.client_player_state(0).ammo[mp40], 90);

        // Bridge sync overrides preferred spawn & supplied state cleanly during `run_frame`.
        let forward_origin = Vec3::new(-300.0, 200.0, 32.0);
        bridge.territory_sync.insert(
            0,
            format!(
                "0|1|0|{:.1}|{:.1}|{:.1}|180.0",
                forward_origin.x, forward_origin.y, forward_origin.z
            ),
        );
        bridge.territory_events.clear();
        host.kill_player(0, 5000, bridge.collision_world());
        host.run_frame(5000 + PLAYER_RESPAWN_DELAY_MS, &mut bridge)
            .expect("respawn at forward");
        assert_eq!(host.client_player_state(0).origin, forward_origin);
        assert!(!host.client_supplied(0));
        assert!(
            !bridge
                .territory_events
                .iter()
                .any(|ev| ev == "rally_consumed:0"),
            "forward spawn must not emit rally_consumed"
        );
    }

    /// Open field with one Axis and one Allied spawn 400 units apart, facing each other.
    fn duel_test_world() -> EgwCollisionWorld {
        let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-200 0 24" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "200 0 24" "angle" "180" }
"#;
        custom_test_world(ents, Vec::new())
    }

    fn think(host: &mut NativeVehicleGameHost, bridge: &mut TestBridge, cid: i32, cmd: UserCmd) {
        bridge.cmds.insert(cid, cmd);
        host.client_think(cid, bridge).expect("client_think");
    }

    #[test]
    fn spawn_loadouts_follow_team_and_class_tables() {
        let mut bridge = TestBridge::new(duel_test_world());
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        host.client_begin(0, &mut bridge).expect("axis");
        host.client_begin(1, &mut bridge).expect("allies");

        // Auto-balanced players spawn as armed soldiers with the team SMG up and loaded.
        let axis = host.client_player_state(0);
        assert_eq!(axis.weapon, WP_MP40);
        assert_eq!(i32::from(axis.stats[STAT_PLAYER_CLASS]), PC_SOLDIER);
        assert_eq!((axis.ammoclip[3], axis.ammo[3]), (30, 60));
        for w in [WP_KNIFE, WP_LUGER, WP_MP40, WP_GRENADE_LAUNCHER] {
            assert!(owns_weapon(axis.weapons, w), "axis soldier missing {w}");
        }
        let allies = host.client_player_state(1);
        assert_eq!(allies.weapon, WP_THOMPSON);
        for w in [WP_KNIFE_KABAR, WP_COLT, WP_THOMPSON, WP_GRENADE_PINEAPPLE] {
            assert!(owns_weapon(allies.weapons, w), "allied soldier missing {w}");
        }
        assert!(bridge.get_configstring(689).contains("\\t\\1\\c\\0"));

        // The remote view of the player carries the held weapon.
        let ents = host.snapshot_entities();
        assert_eq!(
            ents.iter().find(|e| e.number == 1).map(|e| e.weapon),
            Some(WP_THOMPSON)
        );

        // Pmove owns switching: owned weapons raise after the switch delay, unowned / garbage
        // requests are refused.
        let mut t = 0;
        for _ in 0..40 {
            t += 50;
            think(
                &mut host,
                &mut bridge,
                0,
                UserCmd {
                    server_time: t,
                    weapon: WP_LUGER as u8,
                    ..Default::default()
                },
            );
        }
        assert_eq!(host.client_player_state(0).weapon, WP_LUGER);
        for weapon in [WP_K43 as u8, WP_PANZERFAUST as u8, 200, 255] {
            for _ in 0..20 {
                t += 50;
                think(
                    &mut host,
                    &mut bridge,
                    0,
                    UserCmd {
                        server_time: t,
                        weapon,
                        ..Default::default()
                    },
                );
            }
            assert_eq!(host.client_player_state(0).weapon, WP_LUGER, "{weapon}");
        }
    }

    #[test]
    fn pmove_fire_events_drive_hitscan_damage_ammo_and_entity_events() {
        let mut bridge = TestBridge::new(duel_test_world());
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        host.bullet_spread = false;
        host.client_begin(0, &mut bridge).expect("axis shooter");
        host.client_begin(1, &mut bridge).expect("allied target");

        // Lift the (non-thinking) target so the shooter's eye-level ray is a body shot.
        if let Some(p1) = host.players.get_mut(&1) {
            p1.pm_ps.origin = Vec3::new(200.0, 0.0, 40.0);
            p1.wire_ps.origin = Vec3::new(200.0, 0.0, 40.0);
        }
        let attack = |server_time| UserCmd {
            server_time,
            buttons: buttons::BUTTON_ATTACK,
            weapon: WP_MP40 as u8,
            ..Default::default()
        };
        think(&mut host, &mut bridge, 0, attack(50));
        assert_eq!(host.player_health(1), Some(100 - 18), "MP40 body shot");
        let ps = host.client_player_state(0);
        assert_eq!(ps.ammoclip[3], 29, "the shot comes out of the clip");
        assert!(ps.events.contains(&EV_FIRE_WEAPON));
        let shooter = host
            .snapshot_entities()
            .into_iter()
            .find(|e| e.number == 0)
            .expect("shooter entity");
        assert_eq!(shooter.weapon, WP_MP40);
        assert!(shooter.event_sequence > 0);
        assert!(shooter.events.contains(&EV_FIRE_WEAPON));

        // Holding the trigger fires at the MP40's 150 ms rate, not once per command.
        let mut t = 50;
        while t < 1050 {
            t += 50;
            think(&mut host, &mut bridge, 0, attack(t));
        }
        let fired = 30 - i32::from(host.client_player_state(0).ammoclip[3]);
        assert!((6..=9).contains(&fired), "fired {fired} rounds in ~1 s");
        assert_eq!(host.player_health(1), Some(0), "six body shots kill");

        // A level shot at a standing enemy's head is a head shot (at least 50).
        host.respawn_player(1, t);
        if let Some(p1) = host.players.get_mut(&1) {
            p1.pm_ps.origin = Vec3::new(200.0, 0.0, 24.0);
            p1.wire_ps.origin = Vec3::new(200.0, 0.0, 24.0);
        }
        let _ = host.drain_combat_events();
        for _ in 0..10 {
            t += 50;
            think(&mut host, &mut bridge, 0, attack(t));
        }
        let events = host.drain_combat_events();
        assert!(
            events
                .iter()
                .any(|e| e.victim == 1 && e.headshot && e.damage == 50),
            "{events:?}"
        );
    }

    #[test]
    fn limbo_team_and_class_commands_latch_join_and_spectate() {
        let mut bridge = TestBridge::new(duel_test_world());
        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");
        host.client_begin(0, &mut bridge).expect("begin");
        let spawn_count =
            |host: &NativeVehicleGameHost| host.client_player_state(0).persistant[PERS_SPAWN_COUNT];
        let first_spawn = spawn_count(&host);

        // Limbo "OK" (`team r <class> <w1> <w2>`): the first pick re-equips immediately.
        bridge.set_argv(&["team", "r", "1", "0", "0"]);
        host.client_command(0, &mut bridge).expect("medic");
        assert_eq!(host.player_class(0), Some(PC_MEDIC));
        let ps = host.client_player_state(0);
        assert!(owns_weapon(ps.weapons, WP_MEDIC_SYRINGE));
        assert_eq!(i32::from(ps.stats[STAT_PLAYER_CLASS]), PC_MEDIC);
        assert!(
            spawn_count(&host) != first_spawn,
            "re-equip is a cgame respawn"
        );
        assert!(bridge.get_configstring(689).contains("\\c\\1"));

        // Later picks wait for the next spawn.
        host.last_frame_time = 10_000;
        bridge.set_argv(&["team", "r", "4", &WP_K43.to_string(), "0"]);
        host.client_command(0, &mut bridge).expect("covert ops");
        assert_eq!(host.player_class(0), Some(PC_MEDIC));
        assert!(owns_weapon(
            host.client_player_state(0).weapons,
            WP_MEDIC_SYRINGE
        ));
        host.kill_player(0, 10_000, bridge.collision_world());
        host.run_frame(10_000 + PLAYER_RESPAWN_DELAY_MS, &mut bridge)
            .expect("respawn");
        assert_eq!(host.player_class(0), Some(PC_COVERTOPS));
        let ps = host.client_player_state(0);
        assert_eq!(ps.weapon, WP_K43);
        for w in [WP_K43, BG_WP_K43_SCOPE, WP_SILENCER, WP_SATCHEL] {
            assert!(owns_weapon(ps.weapons, w), "covert ops missing {w}");
        }

        // Untrusted class / weapon numbers never break the loadout.
        let now = 10_000 + PLAYER_RESPAWN_DELAY_MS + 10_000;
        host.last_frame_time = now;
        bridge.set_argv(&["team", "r", "99", "-7", "4096"]);
        host.client_command(0, &mut bridge).expect("garbage");
        bridge.set_argv(&["class", "c", "999999999999", "x"]);
        host.client_command(0, &mut bridge).expect("garbage class");
        assert_eq!(host.player_class(0), Some(PC_COVERTOPS));

        // Spectating removes the body and weapons.
        bridge.set_argv(&["team", "s", "0", "0", "0"]);
        host.client_command(0, &mut bridge).expect("spectate");
        let ps = host.client_player_state(0);
        assert_eq!(i32::from(ps.persistant[PERS_TEAM]), TEAM_SPECTATOR);
        assert_eq!(ps.pm_type, PmType::Spectator as i32);
        assert_eq!(ps.weapons, [0, 0]);
        assert!(!host.snapshot_entities().iter().any(|e| e.number == 0));
        assert!(bridge.get_configstring(689).contains("\\t\\3"));

        // Joining a team from spectator spawns right away with the selection (after the switch
        // cooldown).
        host.last_frame_time = now + TEAM_SWITCH_COOLDOWN_MS;
        bridge.set_argv(&["team", "b", "2", &WP_CARBINE.to_string(), "0"]);
        host.client_command(0, &mut bridge).expect("join allies");
        assert_eq!(
            host.players.get(&0).map(|p| p.team),
            Some(EntityTeam::Allies)
        );
        assert_eq!(host.player_class(0), Some(PC_ENGINEER));
        let ps = host.client_player_state(0);
        assert_eq!(ps.weapon, WP_CARBINE);
        assert_eq!(ps.pm_type, PmType::Normal as i32);
        for w in [WP_CARBINE, WP_M7, WP_PLIERS, WP_DYNAMITE, WP_COLT] {
            assert!(owns_weapon(ps.weapons, w), "allied engineer missing {w}");
        }
        assert!(host.snapshot_entities().iter().any(|e| e.number == 0));
    }

    #[test]
    fn weapon_params_parsing_and_damage_rules() {
        assert_eq!(
            parse_team_command("r"),
            Some(TeamChoice::Team(EntityTeam::Axis))
        );
        assert_eq!(
            parse_team_command("Allies"),
            Some(TeamChoice::Team(EntityTeam::Allies))
        );
        assert_eq!(parse_team_command("s"), Some(TeamChoice::Spectator));
        assert_eq!(parse_team_command("auto"), Some(TeamChoice::Auto));
        assert_eq!(parse_team_command("purple"), None);
        assert_eq!(parse_weapon_arg(" 23 "), WP_KAR98);
        for junk in ["", "-1", "0", "56", "65536", "abc"] {
            assert_eq!(parse_weapon_arg(junk), 0, "{junk}");
        }

        let mp40 = bullet_weapon_params(WP_MP40).expect("mp40");
        assert_eq!((mp40.damage, mp40.falloff, mp40.scoped), (18, true, false));
        let k43 = bullet_weapon_params(BG_WP_K43_SCOPE).expect("scoped k43");
        assert_eq!((k43.damage, k43.scoped), (50, true));
        assert_eq!(bullet_weapon_params(WP_KAR98).map(|b| b.damage), Some(34));
        assert_eq!(bullet_weapon_params(WP_FG42).map(|b| b.damage), Some(16));
        assert!(bullet_weapon_params(WP_PLIERS).is_none());
        assert!(bullet_weapon_params(WP_MEDIC_SYRINGE).is_none());
        assert!(ordnance_spec(WP_PANZERFAUST).is_some());
        assert!(ordnance_spec(WP_MP40).is_none());

        let shot = HitscanShot {
            damage: 18,
            range: BULLET_RANGE,
            falloff: true,
            headshot_bonus: true,
            cause: DamageCause::default(),
        };
        assert_eq!(hitscan_player_damage(shot, 1000.0, false), 18);
        assert_eq!(hitscan_player_damage(shot, 4000.0, false), 9);
        assert_eq!(hitscan_player_damage(shot, 100.0, true), 50);
        let rifle = HitscanShot {
            damage: 50,
            falloff: false,
            ..shot
        };
        assert_eq!(hitscan_player_damage(rifle, 4000.0, true), 100);
    }

    const CUSTOM_JEEP_TOML: &str = r#"
schema_version = 1
name = "jeep"
display_name = "Recon Jeep"
class = "wheeled"

[hull]
mins = [-76.0, -38.0, 0.0]
maxs = [76.0, 38.0, 68.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
superstructure_half_length = 0.0

[handling]
max_forward_speed = 520.0
max_reverse_speed = 160.0
acceleration = 360.0
brake_decel = 480.0
rolling_drag = 1.2
lateral_grip = 8.5
turn_rate_deg_per_sec = 82.0
max_steer_angle_deg = 36.0
wheel_radius = 16.0
step_height = 20.0
max_climb_deg = 32.0

[suspension]
probes = [
    [52.0, 30.0],
    [52.0, -30.0],
    [-52.0, 30.0],
    [-52.0, -30.0],
]
sag = 6.0
travel = 12.0
droop = 10.0
damping = 0.4
tilt_rate = 11.0
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.5
explosive = 1.0
anti_tank = 1.5
satchel = 1.5
landmine = 1.5
airstrike = 1.0
artillery = 1.0
flamethrower = 0.8

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [10.0, 14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 68.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
weapon_slot = "top_mg"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
exit_local_offset = [-104.0, 0.0, 0.0]

[[seats]]
label = "Shotgun"
role = "passenger"
attach_tag = "tag_seat_pass_1"
local_offset = [10.0, -14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = true
pitch_min_deg = -70.0
pitch_max_deg = 55.0
exit_local_offset = [10.0, -68.0, 0.0]

[weapons.top_mg]
weapon_ref = "mg42"
pivot_offset = [-36.0, 0.0, 56.0]
muzzle_tag = "tag_muzzle_top_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
model_lod1 = "models/vehicles/jeep_lod1.glb"
hull_node = "hull"
top_mg_node = "top_mg_mount"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]
"#;

    #[test]
    fn custom_vehicle_toml_spawns_drives_guns_exits_and_skips_unknown_types() {
        let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-140 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "420 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "jeep" "team" "axis" "origin" "0 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "hovercraft" "team" "allies" "origin" "260 0 16" }
"#;
        let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
        bridge.add_vfs_file("vehicles/jeep.vehicle.toml", CUSTOM_JEEP_TOML.as_bytes());
        bridge.add_vfs_file("vehicles/broken.vehicle.toml", b"not valid toml {{{");

        let mut host = test_host();
        host.init(0, 1, false, &mut bridge).expect("init");

        // Unknown `hovercraft` spawn was skipped cleanly without panicking; only `jeep` spawned.
        assert_eq!(host.vehicles().len(), 1);
        let jeep = &host.vehicles()[0];
        assert_eq!(jeep.def_id, VehicleDefId(VehicleDefId::FIRST_CUSTOM_ID));
        assert_eq!(jeep.spawn.vehicle_type_name, "jeep");
        assert_eq!(jeep.health, 180);
        assert_eq!(jeep.seat_count(), 3);

        // Configstring publication contains custom `jeep` with exact VFS path & canonical hash.
        let cs_slots: Vec<(u16, String)> = (CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END)
            .map(|i| (i, bridge.get_configstring(i)))
            .collect();
        let decoded =
            decode_vehicle_def_configstrings(cs_slots.iter().map(|(i, s)| (*i, s.as_str())))
                .expect("decode vehicle def configstrings");
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].id, VehicleDefId::FIRST_CUSTOM_ID);
        assert_eq!(decoded[0].name, "jeep");
        assert_eq!(decoded[0].vfs_path, "vehicles/jeep.vehicle.toml");
        assert_eq!(
            decoded[0].content_hash,
            format_vehicle_def_hash(CUSTOM_JEEP_TOML)
        );

        // Wire EntityState encodes custom `def_id` (`2` -> `modelindex = 3`).
        let jeep_es = jeep.to_entity_state(0);
        assert_eq!(
            decode_entity_vehicle_def_id(&jeep_es),
            Some(VehicleDefId::FIRST_CUSTOM_ID)
        );
        assert_eq!(jeep_es.modelindex, 3);

        // Board, drive forward through `vmove_with_spec`, fire rear MG, and exit safely.
        host.client_begin(0, &mut bridge).expect("axis driver");
        host.client_begin(2, &mut bridge).expect("axis gunner");
        if let Some(p0) = host.players.get_mut(&0) {
            p0.pm_ps.origin = Vec3::new(0.0, 70.0, 24.0);
            p0.wire_ps.origin = p0.pm_ps.origin;
        }
        if let Some(p2) = host.players.get_mut(&2) {
            p2.pm_ps.origin = Vec3::new(-40.0, 70.0, 24.0);
            p2.wire_ps.origin = p2.pm_ps.origin;
        }
        let s0 = host
            .try_enter_nearest_vehicle(0, bridge.collision_world())
            .expect("driver boards jeep");
        let s2 = host
            .try_enter_nearest_vehicle(2, bridge.collision_world())
            .expect("gunner boards jeep");
        assert_eq!(s0.seat_index, 0);
        assert_eq!(s2.seat_index, 1);

        let start_x = host.vehicles()[0].move_state.origin.x;
        for step in 1..=25 {
            let t = step * 40;
            host.last_frame_time = t;
            let cmd = UserCmd {
                server_time: t,
                forward_move: 127,
                ..UserCmd::default()
            };
            think(&mut host, &mut bridge, 0, cmd);
        }
        assert!(
            host.vehicles()[0].move_state.origin.x > start_x + 25.0,
            "custom jeep must accelerate forward via vmove_with_spec"
        );

        // Rear MG gunner fires and builds heat according to custom `[weapons.top_mg]`.
        let gunner_cmd = UserCmd {
            server_time: 1040,
            buttons: buttons::BUTTON_ATTACK,
            ..UserCmd::default()
        };
        host.last_frame_time = 1040;
        think(&mut host, &mut bridge, 2, gunner_cmd);
        assert!(host.vehicles()[0].top_mg_heat >= 10.0);

        // Custom `damage_multipliers.bullet = 0.5` scales enemy small-arms hits on the jeep hood.
        host.client_begin(1, &mut bridge).expect("allies shooter");
        let hp_before = host.vehicles()[0].health;
        let jeep_pos = host.vehicles()[0].move_state.origin;
        host.apply_hitscan_ray(
            1,
            1,
            Vec3::new(jeep_pos.x + 56.0, jeep_pos.y + 180.0, jeep_pos.z + 24.0),
            -Vec3::Y,
            40,
            1080,
            bridge.collision_world(),
        );
        assert_eq!(host.vehicles()[0].health, hp_before - 20);

        // Driver exits cleanly outside the custom hull.
        assert!(host.exit_vehicle(0, bridge.collision_world()));
        assert!(host.player_seat(0).is_none());

        // Bot vehicle snapshot exposes custom `def_id` and `spec`.
        let snaps = host.bot_vehicle_snapshots(&|_| false);
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].def_id, VehicleDefId(VehicleDefId::FIRST_CUSTOM_ID));
        assert_eq!(snaps[0].spec.name, "jeep");
        assert_eq!(snaps[0].seats.len(), 3);
    }
}
