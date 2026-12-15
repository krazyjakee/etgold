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
    /// Optional forward capture flag (`flag_id` key) whose current owner controls this pad.
    pub flag_id: Option<String>,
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
            || self.flag_id.is_some()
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

struct VehiclePadKeys {
    team_owner: bool,
    region_id: Option<String>,
    flag_id: Option<String>,
    objective_id: Option<String>,
    requires_objectives: Vec<String>,
}

/// Parse the `vehicle_spawn` pad-gating keys (`team "owner"`, `region_id`, `flag_id`,
/// `objective_id`, `requires_objectives`).
fn parse_vehicle_pad_keys(
    props: &HashMap<String, String>,
    origin: Vec3,
    warn: bool,
) -> VehiclePadKeys {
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
    let flag_id = non_empty("flag_id");
    let objective_id = non_empty("objective_id");
    let requires_objectives = parse_objective_id_list(props.get("requires_objectives"));
    if warn && team_owner && region_id.is_none() && flag_id.is_none() {
        tracing::warn!(
            ?origin,
            "vehicle_spawn with team \"owner\" has no region_id or flag_id; the pad will never spawn"
        );
    }
    VehiclePadKeys {
        team_owner,
        region_id,
        flag_id,
        objective_id,
        requires_objectives,
    }
}

/// Parsed player spawn point from the map entity lump.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSpawnDef {
    /// Nearest one-based team_WOLF_objective for setspawnpt on classic BSPs.
    pub classic_target: Option<usize>,
    pub team: EntityTeam,
    pub origin: Vec3,
    pub yaw_deg: f32,
    /// Optional `requires_objectives` gate: every listed `objective_id` must be complete before
    /// this spawn point activates.
    pub requires_objectives: Vec<String>,
    /// Optional forward capture flag (`flag_id` key): spawn is active for `team` only while `team`
    /// owns this flag (shared `info_player_deathmatch` spawns follow whichever team holds it).
    pub flag_id: Option<String>,
    /// Optional explicit stage priority (`stage` / `spawn_priority` key, `0` = infer from
    /// `requires_objectives.len()`).
    pub stage_priority: i32,
}

impl PlayerSpawnDef {
    /// `true` when all `requires_objectives` prerequisites for this spawn are complete.
    #[must_use]
    pub fn is_active(&self, objectives: &MapObjectives) -> bool {
        objectives.are_objectives_complete(&self.requires_objectives)
    }

    /// `true` when this spawn is currently usable by `team` (checks `requires_objectives` and any
    /// attached `flag_id`).
    #[must_use]
    pub fn is_active_for_team(&self, team: EntityTeam, objectives: &MapObjectives) -> bool {
        if team == EntityTeam::Neutral || !self.is_active(objectives) {
            return false;
        }
        if let Some(flag_id) = self.flag_id.as_deref() {
            let owner = objectives.capture_flag_owner(flag_id);
            if self.team == EntityTeam::Neutral {
                return owner == Some(team);
            }
            return self.team == team && owner == Some(team);
        }
        self.team == team
    }

    /// Effective stage priority tier (explicit `stage` if `> 0`, else `requires_objectives.len()`).
    #[must_use]
    fn effective_stage_priority(&self) -> i32 {
        if self.stage_priority > 0 {
            self.stage_priority
        } else {
            self.requires_objectives.len() as i32
        }
    }

    /// All active spawns for `team` whose `requires_objectives` and `flag_id` ownership allow use.
    #[must_use]
    pub fn all_active_for_team<'a>(
        spawns: &'a [Self],
        team: EntityTeam,
        objectives: &MapObjectives,
    ) -> Vec<&'a Self> {
        spawns
            .iter()
            .filter(|s| s.is_active_for_team(team, objectives))
            .collect()
    }

    /// Preferred active spawns for `team`: prefers the deepest unlocked stage (explicit `stage` or
    /// `requires_objectives.len()`), and within a stage prefers held forward `flag_id` spawns over
    /// rear HQ spawns.
    #[must_use]
    pub fn select_active_for_team<'a>(
        spawns: &'a [Self],
        team: EntityTeam,
        objectives: &MapObjectives,
    ) -> Vec<&'a Self> {
        let active = Self::all_active_for_team(spawns, team, objectives);
        let Some(best_tier) = active
            .iter()
            .map(|s| (s.effective_stage_priority(), s.flag_id.is_some()))
            .max()
        else {
            return active;
        };
        active
            .into_iter()
            .filter(|s| (s.effective_stage_priority(), s.flag_id.is_some()) == best_tier)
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
        let pad = parse_vehicle_pad_keys(&props, origin, false);

        spawns.push(VehicleSpawnDef {
            vehicle_type: vtype,
            def_id,
            team_defs: VehicleTeamDefs::uniform(def_id),
            vehicle_type_name,
            team,
            origin,
            yaw_deg,
            respawn_ms,
            team_owner: pad.team_owner,
            region_id: pad.region_id,
            flag_id: pad.flag_id,
            objective_id: pad.objective_id,
            requires_objectives: pad.requires_objectives,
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
        let pad = parse_vehicle_pad_keys(&props, origin, true);

        spawns.push(VehicleSpawnDef {
            vehicle_type: vtype,
            def_id,
            team_defs,
            vehicle_type_name: spec.name.clone(),
            team,
            origin,
            yaw_deg,
            respawn_ms,
            team_owner: pad.team_owner,
            region_id: pad.region_id,
            flag_id: pad.flag_id,
            objective_id: pad.objective_id,
            requires_objectives: pad.requires_objectives,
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
    parse_spawns_with_checkpoints(entity_string, Default::default())
}

pub(super) fn parse_spawns_with_checkpoints(
    entity_string: &str,
    mut checkpoints: std::collections::HashMap<String, String>,
) -> Vec<PlayerSpawnDef> {
    let mut out = Vec::new();
    let blocks = parse_entity_blocks(entity_string);
    let flags = |p: &std::collections::HashMap<String, String>| {
        p.get("spawnflags")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
    };
    // Classic team spawns use bit 2 for initially active. Respect explicit
    // forward checkpoint ownership, keeping unflagged native maps unchanged.
    let mut anchors = Vec::new();
    // A wide group (particularly a parachute insertion) can straddle
    // multiple markers. Associate its center once so choosing the insertion
    // doesn't silently move part of the spawn wave to a different group.
    let mut centers = std::collections::HashMap::<String, (Vec3, usize)>::new();
    let mut gated = std::collections::HashSet::new();
    for e in &blocks {
        let Some(class) = e.get("classname") else {
            continue;
        };
        if (class.eq_ignore_ascii_case("team_CTF_redspawn")
            || class.eq_ignore_ascii_case("team_CTF_bluespawn"))
            && let Some(target) = e.get("targetname").filter(|s| !s.is_empty())
            && let Some(pos) = e.get("origin").and_then(|s| parse_vec3(s))
        {
            let (sum, count) = centers.entry(target.to_ascii_lowercase()).or_default();
            *sum += pos;
            *count += 1;
        }
        if class.eq_ignore_ascii_case("team_WOLF_objective")
            && anchors.len() < 16
            && let Some(pos) = e.get("origin").and_then(|s| parse_vec3(s))
        {
            anchors.push(pos);
        } else if class.eq_ignore_ascii_case("team_WOLF_checkpoint")
            && let Some(target) = e.get("target")
            && let Some(id) = e
                .get("flag_id")
                .or_else(|| e.get("scriptname"))
                .or_else(|| e.get("targetname"))
        {
            checkpoints.insert(target.to_ascii_lowercase(), id.clone());
        } else if flags(e) & 2 != 0
            && (class.eq_ignore_ascii_case("team_CTF_redspawn")
                || class.eq_ignore_ascii_case("team_CTF_bluespawn"))
        {
            gated.insert(class.to_ascii_lowercase());
        }
    }
    for props in blocks {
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
        let flag_id = props
            .get("flag_id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>())
            .or_else(|| {
                props
                    .get("targetname")
                    .and_then(|name| checkpoints.get(&name.to_ascii_lowercase()))
                    .cloned()
            });
        if flag_id.is_none()
            && requires_objectives.is_empty()
            && flags(&props) & 2 == 0
            && gated.contains(&classname.to_ascii_lowercase())
        {
            continue;
        }
        let stage_priority = props
            .get("stage")
            .or_else(|| props.get("spawn_priority"))
            .and_then(|s| s.trim().parse::<i32>().ok())
            .map_or(0, |v| v.clamp(0, 64));
        let center = props
            .get("targetname")
            .and_then(|name| centers.get(&name.to_ascii_lowercase()))
            .map_or(origin, |(sum, n)| *sum / *n as f32);
        let classic_target = anchors
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                a.distance_squared(center)
                    .total_cmp(&b.distance_squared(center))
            })
            .map(|(idx, _)| idx + 1);
        out.push(PlayerSpawnDef {
            classic_target,
            team,
            origin,
            yaw_deg,
            requires_objectives,
            flag_id,
            stage_priority,
        });
    }
    out
}

pub(in crate::vehicles) use crate::world::parse_entity_blocks;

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
    fn spawn_selection_keeps_wide_insertion_groups_together() {
        let spawns = parse_player_spawns(
            r#"
        { "classname" "team_WOLF_objective" "origin" "0 0 0" }
        { "classname" "team_WOLF_objective" "origin" "500 0 0" }
        { "classname" "team_CTF_bluespawn" "targetname" "drop" "origin" "0 0 0" }
        { "classname" "team_CTF_bluespawn" "targetname" "drop" "origin" "300 0 0" }
        "#,
        );
        assert_eq!(spawns.len(), 2);
        assert!(spawns.iter().all(|s| s.classic_target == Some(1)));
    }

    #[test]
    fn classic_spawns_wait_for_the_forward_flag() {
        let ents = r#"
        { "classname" "team_WOLF_objective" "origin" "0 0 0" }
        { "classname" "team_WOLF_objective" "origin" "20 0 0" }
        { "classname" "team_CTF_bluespawn" "targetname" "forward" "spawnflags" "1" "origin" "0 0 0" }
        { "classname" "team_CTF_bluespawn" "targetname" "future" "spawnflags" "1" "origin" "10 0 0" }
        { "classname" "team_CTF_bluespawn" "targetname" "base" "spawnflags" "3" "origin" "20 0 0" }
        { "classname" "team_WOLF_checkpoint" "target" "forward" "targetname" "camp" "origin" "0 0 0" }
        "#;
        let points = parse_player_spawns(ents);
        let objectives = MapObjectives::from_entity_string(ents);
        let active = PlayerSpawnDef::all_active_for_team(&points, EntityTeam::Allies, &objectives);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].origin.x, 20.0);
        assert_eq!(active[0].classic_target, Some(2));
        assert_eq!(points[0].flag_id.as_deref(), Some("camp"));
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

    #[test]
    fn forward_capture_flag_flips_spawns_and_locks_on_stage_objectives() {
        let ents = r#"
{ "classname" "egw_objective" "objective_id" "s1_a" "kind" "destructible" "team" "axis" "origin" "0 0 0" }
{ "classname" "egw_objective" "objective_id" "s1_b" "kind" "destructible" "team" "axis" "origin" "100 0 0" }
{ "classname" "egw_capture_flag" "flag_id" "flag_town" "flag_name" "Dublon Town"
  "initial_team" "axis" "lock_on_objectives" "s1_a;s1_b" "origin" "500 0 32" "radius" "96" }
{ "classname" "team_CTF_bluespawn" "origin" "-500 0 32" }
{ "classname" "info_player_deathmatch" "origin" "520 0 32" "flag_id" "flag_town" }
{ "classname" "team_CTF_bluespawn" "origin" "1500 0 32" "requires_objectives" "s1_a;s1_b" "stage" "2" }
"#;
        let mut objectives = MapObjectives::from_entity_string(ents);
        let spawns = parse_player_spawns(ents);
        assert_eq!(
            objectives.capture_flag_owner("flag_town"),
            Some(EntityTeam::Axis)
        );
        // Initially Allies spawn at rear HQ while Axis hold the forward town flag.
        let allies =
            PlayerSpawnDef::select_active_for_team(&spawns, EntityTeam::Allies, &objectives);
        assert_eq!(allies.len(), 1);
        assert_eq!(allies[0].origin, Vec3::new(-500.0, 0.0, 32.0));

        // Allies capture the forward flag -> Allies spawn at town square.
        assert!(
            objectives
                .try_touch_capture_flag(1, EntityTeam::Allies, Vec3::new(500.0, 10.0, 32.0))
                .is_some()
        );
        let allies =
            PlayerSpawnDef::select_active_for_team(&spawns, EntityTeam::Allies, &objectives);
        assert_eq!(allies.len(), 1);
        assert_eq!(allies[0].origin, Vec3::new(520.0, 0.0, 32.0));

        // Axis recapture after the handover and before Stage 1 completes.
        objectives.advance_flags(1000);
        assert!(
            objectives
                .try_touch_capture_flag(2, EntityTeam::Axis, Vec3::new(500.0, 0.0, 32.0))
                .is_some()
        );
        let allies =
            PlayerSpawnDef::select_active_for_team(&spawns, EntityTeam::Allies, &objectives);
        assert_eq!(allies[0].origin, Vec3::new(-500.0, 0.0, 32.0));

        // Complete both Stage 1 objectives -> flag locks permanently to Allies and Stage 2 unlocks.
        assert!(objectives.destroy(0, EntityTeam::Allies));
        assert!(objectives.destroy(1, EntityTeam::Allies));
        assert_eq!(objectives.tick_capture_flag_locks(), vec![0]);
        assert_eq!(
            objectives.capture_flag_owner("flag_town"),
            Some(EntityTeam::Allies)
        );
        // Axis can no longer recapture a locked flag.
        assert!(
            objectives
                .try_touch_capture_flag(2, EntityTeam::Axis, Vec3::new(500.0, 0.0, 32.0))
                .is_none()
        );
        let allies =
            PlayerSpawnDef::select_active_for_team(&spawns, EntityTeam::Allies, &objectives);
        assert_eq!(allies.len(), 1);
        assert_eq!(allies[0].origin, Vec3::new(1500.0, 0.0, 32.0));
    }
}
