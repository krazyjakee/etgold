use std::collections::HashMap;

use etgold_bsp::parse_vec3;
use etgold_physics::{
    VehicleDefId, VehicleDefRegistry, VehicleType, normalize_vehicle_name, vehicle_spec,
};
use glam::Vec3;

use super::defs::legacy_vehicle_type_for_spec;
use crate::interest::EntityTeam;
use crate::world::tokenize_entity_string;

/// Parsed `vehicle_spawn` map entity definition.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleSpawnDef {
    /// Legacy built-in archetype (`Tank` or `TransportTruck`; class fallback for custom vehicles).
    pub vehicle_type: VehicleType,
    /// Stable registry vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub def_id: VehicleDefId,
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
    pub team: EntityTeam,
    pub origin: Vec3,
    pub yaw_deg: f32,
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
