use std::collections::HashMap;

use etgold_bsp::parse_vec3;
use etgold_physics::{VehicleType, vehicle_spec};
use glam::Vec3;

use crate::interest::EntityTeam;
use crate::world::tokenize_entity_string;

/// Parsed `vehicle_spawn` map entity definition.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleSpawnDef {
    pub vehicle_type: VehicleType,
    pub team: EntityTeam,
    pub origin: Vec3,
    pub yaw_deg: f32,
    pub respawn_ms: i32,
}

/// Parsed player spawn point from the map entity lump.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerSpawnDef {
    pub team: EntityTeam,
    pub origin: Vec3,
    pub yaw_deg: f32,
}

/// Parse all `vehicle_spawn` entities from an id Tech 3 / `.egw` entity lump string.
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
        let vtype = props
            .get("vehicle_type")
            .and_then(|s| VehicleType::parse(s))
            .unwrap_or(VehicleType::Tank);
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

        spawns.push(VehicleSpawnDef {
            vehicle_type: vtype,
            team,
            origin,
            yaw_deg,
            respawn_ms,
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
