use std::collections::HashMap;

use etgold_bsp::parse_vec3;
use etgold_physics::vehicle::definition::VehicleFaction;
use etgold_physics::{
    VehicleDefId, VehicleDefRegistry, VehicleType, normalize_vehicle_name, vehicle_spec,
};
use glam::Vec3;

use super::defs::legacy_vehicle_type_for_spec;
use crate::interest::EntityTeam;
use crate::objectives::{MapObjectives, parse_objective_id_list};
use crate::world::tokenize_entity_string;

/// Vehicle definition a `vehicle_spawn` pad spawns for each owning team (#172).
///
/// Resolved per team from the pad keys, highest precedence first:
/// 1. `vehicle_type_axis` / `vehicle_type_allies`: explicit definition for that team;
/// 2. `vehicle_type`: explicit definition for every team (classic pads, e.g. `"tank"`);
/// 3. `vehicle_role` (e.g. `"tank"`, `"transport_truck"`): the owning team's definition for that
///    role ([`VehicleDefRegistry::resolve_role`]: Allied Churchill vs Axis Jagdpanther, ...);
/// 4. otherwise the built-in `tank`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VehicleTeamDefs {
    /// Definition for a neutral pad (or a `team "owner"` pad before ownership is known).
    pub neutral: VehicleDefId,
    /// Definition spawned for the Axis.
    pub axis: VehicleDefId,
    /// Definition spawned for the Allies.
    pub allies: VehicleDefId,
}

impl VehicleTeamDefs {
    /// The same definition for every team.
    #[must_use]
    pub const fn uniform(def_id: VehicleDefId) -> Self {
        Self {
            neutral: def_id,
            axis: def_id,
            allies: def_id,
        }
    }

    /// Definition the pad spawns for `team`.
    #[must_use]
    pub const fn for_team(&self, team: EntityTeam) -> VehicleDefId {
        match team {
            EntityTeam::Axis => self.axis,
            EntityTeam::Allies => self.allies,
            EntityTeam::Neutral => self.neutral,
        }
    }
}

/// Parsed `vehicle_spawn` map entity definition.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleSpawnDef {
    /// Legacy built-in archetype (`Tank` or `TransportTruck`; class fallback for custom vehicles).
    pub vehicle_type: VehicleType,
    /// Stable registry vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`)
    /// spawned for [`Self::team`].
    pub def_id: VehicleDefId,
    /// Per-team definitions; `team "owner"` pads switch between them as ownership changes.
    pub team_defs: VehicleTeamDefs,
    /// Normalized lowercase vehicle definition name (e.g. `"tank"`, `"transport_truck"`, `"jeep"`).
    pub vehicle_type_name: String,
    pub team: EntityTeam,
    pub origin: Vec3,
    pub yaw_deg: f32,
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
    /// Optional `requires_objectives` gate: every listed `objective_id` must be complete before
    /// this vehicle pad activates.
    pub requires_objectives: Vec<String>,
}

impl VehicleSpawnDef {
    /// `true` when the pad's spawning depends on territory ownership, a region or an objective,
    /// so it is driven by the pad sync in `run_frame` instead of spawning unconditionally.
    #[must_use]
    pub fn is_gated(&self) -> bool {
        self.team_owner
            || self.region_id.is_some()
            || self.objective_id.is_some()
            || !self.requires_objectives.is_empty()
    }

    /// `true` when both the operational `objective_id` (if any) and every prerequisite in
    /// `requires_objectives` allow this pad to spawn.
    #[must_use]
    pub fn objectives_allow(&self, objectives: &MapObjectives) -> bool {
        if let Some(objective_id) = self.objective_id.as_deref()
            && !objectives.is_operational(objective_id)
        {
            return false;
        }
        objectives.are_objectives_complete(&self.requires_objectives)
    }
}

/// Parse the `vehicle_spawn` pad-gating keys (`team "owner"`, `region_id`, `objective_id`,
/// `requires_objectives`).
fn parse_vehicle_pad_keys(
    props: &HashMap<String, String>,
    origin: Vec3,
    warn: bool,
) -> (bool, Option<String>, Option<String>, Vec<String>) {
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
    let requires_objectives = parse_objective_id_list(props.get("requires_objectives"));
    if warn && team_owner && region_id.is_none() {
        tracing::warn!(
            ?origin,
            "vehicle_spawn with team \"owner\" has no region_id; the pad will never spawn"
        );
    }
    (team_owner, region_id, objective_id, requires_objectives)
}

/// Parsed player spawn point from the map entity lump.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSpawnDef {
    pub team: EntityTeam,
    pub origin: Vec3,
    pub yaw_deg: f32,
    /// Optional `requires_objectives` gate: every listed `objective_id` must be complete before
    /// this spawn point activates.
    pub requires_objectives: Vec<String>,
}

impl PlayerSpawnDef {
    /// `true` when all `requires_objectives` prerequisites for this spawn are complete.
    #[must_use]
    pub fn is_active(&self, objectives: &MapObjectives) -> bool {
        objectives.are_objectives_complete(&self.requires_objectives)
    }

    /// All active spawns for `team` whose `requires_objectives` are satisfied.
    #[must_use]
    pub fn all_active_for_team<'a>(
        spawns: &'a [Self],
        team: EntityTeam,
        objectives: &MapObjectives,
    ) -> Vec<&'a Self> {
        spawns
            .iter()
            .filter(|s| s.team == team && s.is_active(objectives))
            .collect()
    }

    /// Preferred active spawns for `team`: if any stage-gated spawns (`requires_objectives`
    /// non-empty) are unlocked, prefer the deepest unlocked stage (largest prerequisite count);
    /// otherwise return all active ungated team spawns.
    #[must_use]
    pub fn select_active_for_team<'a>(
        spawns: &'a [Self],
        team: EntityTeam,
        objectives: &MapObjectives,
    ) -> Vec<&'a Self> {
        let active = Self::all_active_for_team(spawns, team, objectives);
        let max_depth = active
            .iter()
            .map(|s| s.requires_objectives.len())
            .max()
            .unwrap_or(0);
        if max_depth == 0 {
            return active;
        }
        active
            .into_iter()
            .filter(|s| s.requires_objectives.len() == max_depth)
            .collect()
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
            .or_else(|| props.get("vehicle_role"))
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
        let (team_owner, region_id, objective_id, requires_objectives) =
            parse_vehicle_pad_keys(&props, origin, false);

        spawns.push(VehicleSpawnDef {
            vehicle_type: vtype,
            def_id,
            team_defs: VehicleTeamDefs::uniform(def_id),
            vehicle_type_name,
            team,
            origin,
            yaw_deg,
            respawn_ms,
            team_owner,
            region_id,
            objective_id,
            requires_objectives,
        });
    }
    spawns
}

/// Parse `vehicle_spawn` entities against `registry`, accepting any registered vehicle name
/// (built-in or custom) and skipping unknown `vehicle_type` values with a warning.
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
        let Some(team_defs) = resolve_pad_team_defs(&props, registry, Some(origin)) else {
            continue;
        };
        let team = props
            .get("team")
            .map(|s| parse_team(s))
            .unwrap_or(EntityTeam::Neutral);
        let def_id = team_defs.for_team(team);
        let Some(spec) = registry.get_spec(def_id) else {
            continue;
        };
        let vtype = legacy_vehicle_type_for_spec(spec);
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
        let (team_owner, region_id, objective_id, requires_objectives) =
            parse_vehicle_pad_keys(&props, origin, true);

        spawns.push(VehicleSpawnDef {
            vehicle_type: vtype,
            def_id,
            team_defs,
            vehicle_type_name: spec.name.clone(),
            team,
            origin,
            yaw_deg,
            respawn_ms,
            team_owner,
            region_id,
            objective_id,
            requires_objectives,
        });
    }
    spawns
}

/// Resolve a `vehicle_spawn` pad's per-team definitions (see [`VehicleTeamDefs`]), or `None`
/// (with a warning when `warn_at` is set) when its `vehicle_type` / `vehicle_role` names no
/// registered definition. An unknown per-team `vehicle_type_<team>` falls back to the pad's
/// common definition.
fn resolve_pad_team_defs(
    props: &HashMap<String, String>,
    registry: &VehicleDefRegistry,
    warn_at: Option<Vec3>,
) -> Option<VehicleTeamDefs> {
    let key = |k: &str| props.get(k).map(|s| s.trim()).filter(|s| !s.is_empty());
    let explicit = key("vehicle_type");
    let role = key("vehicle_role");
    let common = |faction: Option<VehicleFaction>| match (explicit, role) {
        (Some(name), _) => registry.id_by_name(name),
        (None, Some(role)) => registry.resolve_role(role, faction),
        (None, None) => Some(VehicleDefId::TANK),
    };
    let Some(neutral) = common(None) else {
        if let Some(origin) = warn_at {
            tracing::warn!(
                vehicle_type = explicit.unwrap_or_default(),
                vehicle_role = role.unwrap_or_default(),
                ?origin,
                "skipping vehicle_spawn with unknown vehicle_type / vehicle_role"
            );
        }
        return None;
    };
    let for_team = |faction: VehicleFaction, team_key: &str| {
        if let Some(name) = key(team_key) {
            if let Some(id) = registry.id_by_name(name) {
                return id;
            }
            if let Some(origin) = warn_at {
                tracing::warn!(
                    key = team_key,
                    vehicle_type = name,
                    ?origin,
                    "vehicle_spawn names an unknown team vehicle; using the pad's vehicle"
                );
            }
        }
        common(Some(faction)).unwrap_or(neutral)
    };
    Some(VehicleTeamDefs {
        neutral,
        axis: for_team(VehicleFaction::Axis, "vehicle_type_axis"),
        allies: for_team(VehicleFaction::Allies, "vehicle_type_allies"),
    })
}

/// Every registered definition a `vehicle_spawn` in `entity_string` can spawn (its fixed team's,
/// or every team's for a `team "owner"` pad), resolved quietly for configstring publication.
pub(in crate::vehicles) fn referenced_pad_def_ids(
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
        let Some(defs) = resolve_pad_team_defs(&props, registry, None) else {
            continue;
        };
        match props.get("team") {
            Some(team) if team.trim().eq_ignore_ascii_case("owner") => {
                out.extend([defs.neutral, defs.axis, defs.allies]);
            }
            team => out.push(defs.for_team(team.map_or(EntityTeam::Neutral, |t| parse_team(t)))),
        }
    }
    out.sort_unstable();
    out.dedup();
    out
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
        let requires_objectives = parse_objective_id_list(props.get("requires_objectives"));
        out.push(PlayerSpawnDef {
            team,
            origin,
            yaw_deg,
            requires_objectives,
        });
    }
    out
}

pub(in crate::vehicles) fn parse_entity_blocks(
    entity_string: &str,
) -> Vec<HashMap<String, String>> {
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

pub(in crate::vehicles) fn parse_team(raw: &str) -> EntityTeam {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("axis") || t.eq_ignore_ascii_case("red") || t == "1" {
        EntityTeam::Axis
    } else if t.eq_ignore_ascii_case("allies") || t.eq_ignore_ascii_case("blue") || t == "2" {
        EntityTeam::Allies
    } else {
        EntityTeam::Neutral
    }
}

#[cfg(test)]
mod tests {
    use etgold_physics::vehicle::definition::STOCK_TEAM_VEHICLE_DEFS;

    use super::*;

    fn registry_with_stock_team_defs() -> VehicleDefRegistry {
        let mut registry = VehicleDefRegistry::with_builtins();
        for (_, toml) in STOCK_TEAM_VEHICLE_DEFS {
            registry
                .register_from_toml(toml)
                .expect("stock team def registers");
        }
        registry
    }

    #[test]
    fn role_pads_spawn_each_teams_own_vehicle_and_explicit_types_win() {
        let registry = registry_with_stock_team_defs();
        let id = |name: &str| registry.id_by_name(name).expect("registered");
        let ents = r#"
{ "classname" "vehicle_spawn" "vehicle_role" "tank" "team" "axis" "origin" "0 0 16" }
{ "classname" "vehicle_spawn" "vehicle_role" "tank" "team" "allies" "origin" "300 0 16" }
{ "classname" "vehicle_spawn" "vehicle_role" "transport_truck" "team" "allies" "origin" "600 0 16" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "axis" "origin" "900 0 16" }
{ "classname" "vehicle_spawn" "vehicle_role" "tank" "vehicle_type_axis" "transport_truck" "team" "owner" "region_id" "depot" "origin" "1200 0 16" }
{ "classname" "vehicle_spawn" "vehicle_role" "hovercraft" "team" "axis" "origin" "1500 0 16" }
"#;
        let spawns = parse_vehicle_spawns_with_registry(ents, &registry);
        assert_eq!(spawns.len(), 5, "unknown role pad is skipped");

        assert_eq!(spawns[0].def_id, id("axis_tank"));
        assert_eq!(spawns[0].vehicle_type_name, "axis_tank");
        assert_eq!(spawns[0].vehicle_type, VehicleType::Tank);
        assert_eq!(spawns[1].def_id, id("allied_tank"));
        assert_eq!(spawns[2].def_id, id("allied_truck"));
        assert_eq!(spawns[2].vehicle_type, VehicleType::TransportTruck);

        // Classic pads naming `tank` keep the built-in tank for every team.
        assert_eq!(spawns[3].def_id, VehicleDefId::TANK);
        assert_eq!(
            spawns[3].team_defs,
            VehicleTeamDefs::uniform(VehicleDefId::TANK)
        );

        // `team "owner"` pads resolve every team up front; a per-team key overrides the role.
        let owner = &spawns[4];
        assert!(owner.team_owner);
        assert_eq!(owner.def_id, VehicleDefId::TANK);
        assert_eq!(
            owner.team_defs.for_team(EntityTeam::Neutral),
            VehicleDefId::TANK
        );
        assert_eq!(
            owner.team_defs.for_team(EntityTeam::Axis),
            VehicleDefId::TRANSPORT_TRUCK
        );
        assert_eq!(
            owner.team_defs.for_team(EntityTeam::Allies),
            id("allied_tank")
        );

        let referenced = referenced_pad_def_ids(ents, &registry);
        for name in [
            "tank",
            "transport_truck",
            "axis_tank",
            "allied_tank",
            "allied_truck",
        ] {
            assert!(referenced.contains(&id(name)), "{name} referenced");
        }
        assert!(!referenced.contains(&id("axis_truck")));
    }

    #[test]
    fn registry_free_parse_treats_roles_as_their_archetype() {
        let spawns = parse_vehicle_spawns(
            r#"{ "classname" "vehicle_spawn" "vehicle_role" "transport_truck" "team" "axis" }"#,
        );
        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].vehicle_type, VehicleType::TransportTruck);
        assert_eq!(
            spawns[0].team_defs,
            VehicleTeamDefs::uniform(VehicleDefId::TRANSPORT_TRUCK)
        );
    }

    #[test]
    fn requires_objectives_gates_player_spawns_and_vehicle_pads() {
        let ents = r#"
{ "classname" "egw_objective" "objective_id" "gate_a" "kind" "destructible" "team" "axis"
  "origin" "0 0 0" }
{ "classname" "egw_objective" "objective_id" "bridge_b" "kind" "constructible" "team" "allies"
  "origin" "200 0 0" "build_time_ms" "1000" "requires_objectives" "gate_a" }
{ "classname" "team_CTF_bluespawn" "origin" "0 0 32" }
{ "classname" "team_CTF_bluespawn" "origin" "500 0 32" "requires_objectives" "gate_a" }
{ "classname" "team_CTF_bluespawn" "origin" "1000 0 32" "requires_objectives" "gate_a, bridge_b" }
{ "classname" "vehicle_spawn" "vehicle_type" "tank" "team" "allies" "origin" "600 0 16"
  "requires_objectives" "gate_a" }
"#;
        let mut objectives = MapObjectives::from_entity_string(ents);
        let player_spawns = parse_player_spawns(ents);
        let vehicle_spawns = parse_vehicle_spawns(ents);
        assert_eq!(player_spawns.len(), 3);
        assert_eq!(vehicle_spawns.len(), 1);
        assert!(vehicle_spawns[0].is_gated());
        assert!(!vehicle_spawns[0].objectives_allow(&objectives));

        // Before gate_a is blown, only the ungated base spawn is active.
        let stage1 =
            PlayerSpawnDef::select_active_for_team(&player_spawns, EntityTeam::Allies, &objectives);
        assert_eq!(stage1.len(), 1);
        assert_eq!(stage1[0].origin, Vec3::new(0.0, 0.0, 32.0));

        // Blow gate_a -> forward spawn 1 and the tank pad unlock!
        assert!(objectives.destroy(0, EntityTeam::Allies));
        assert!(vehicle_spawns[0].objectives_allow(&objectives));
        let stage2 =
            PlayerSpawnDef::select_active_for_team(&player_spawns, EntityTeam::Allies, &objectives);
        assert_eq!(stage2.len(), 1);
        assert_eq!(stage2[0].origin, Vec3::new(500.0, 0.0, 32.0));
        assert_eq!(
            PlayerSpawnDef::all_active_for_team(&player_spawns, EntityTeam::Allies, &objectives)
                .len(),
            2
        );

        // Build bridge_b -> deepest forward spawn (2 prerequisites) takes precedence.
        assert!(
            objectives
                .contribute_build(1, EntityTeam::Allies, 1000, 100)
                .is_some()
        );
        let stage3 =
            PlayerSpawnDef::select_active_for_team(&player_spawns, EntityTeam::Allies, &objectives);
        assert_eq!(stage3.len(), 1);
        assert_eq!(stage3[0].origin, Vec3::new(1000.0, 0.0, 32.0));
    }
}
