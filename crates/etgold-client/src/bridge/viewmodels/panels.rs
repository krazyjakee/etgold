//! Scoreboard, fireteam, command map and limbo view-models.

use bevy::prelude::*;
use etgold_cgame::{CGameState, Team as CgTeam};

use super::{ui_class, ui_team};
use crate::ui::{
    FireteamMember, FireteamViewModel, LimboViewModel, MapMarker, MapMarkerKind, ScoreboardPlayer,
    ScoreboardViewModel, SpawnPointPin,
};

/// Rebuilds the scoreboard roster from `CS_PLAYERS` and `scores`.
pub fn build_scoreboard(sb: &mut ScoreboardViewModel, state: &CGameState) {
    sb.server_name.clone_from(&state.match_info.hostname);
    sb.map_name.clone_from(&state.match_info.map_name);
    sb.axis_players.clear();
    sb.allies_players.clear();
    sb.spectators.clear();
    for player in state.scoreboard_sorted() {
        let row = ScoreboardPlayer {
            name: player.name.clone(),
            class: ui_class(player.class),
            xp: player.score,
            kills: player.kills,
            deaths: player.deaths,
            ping_ms: player.ping.max(0).unsigned_abs(),
            ready: false,
            is_bot: false,
        };
        match player.team {
            CgTeam::Axis => sb.axis_players.push(row),
            CgTeam::Allies => sb.allies_players.push(row),
            CgTeam::Spectator | CgTeam::Free => sb.spectators.push(player.name.clone()),
        }
    }
}

/// Rebuilds the fireteam overlay for the fireteam containing the local player.
///
/// Other members' health is not networked to the client outside their entity state, so they
/// show full health; the local player uses the HUD vitals.
pub fn build_fireteam(ft: &mut FireteamViewModel, state: &CGameState, local_health: (i32, i32)) {
    let local = state.local_client_num;
    let Some(team) = state
        .fireteams
        .values()
        .find(|f| f.members.contains(&local))
    else {
        ft.in_fireteam = false;
        ft.fireteam_name.clear();
        ft.members.clear();
        return;
    };
    ft.in_fireteam = true;
    ft.fireteam_name.clone_from(&team.name);
    ft.members = team
        .members
        .iter()
        .filter_map(|cid| state.players.get(cid))
        .map(|p| {
            let (health, max_health) = if p.client_num == local {
                local_health
            } else {
                (100, 100)
            };
            FireteamMember {
                name: p.name.clone(),
                class: ui_class(p.class),
                health,
                max_health,
                location: String::new(),
                is_leader: p.client_num == team.leader_client_num,
            }
        })
        .collect();
}

/// Normalizes world `(x, y)` positions into `0.1..=0.9` command-map coordinates (north up).
fn command_map_projector(points: &[glam::Vec3]) -> impl Fn(glam::Vec3) -> [f32; 2] {
    let (mut min, mut max) = (glam::Vec2::splat(f32::MAX), glam::Vec2::splat(f32::MIN));
    for p in points {
        min = min.min(p.truncate());
        max = max.max(p.truncate());
    }
    let span = (max - min).max(glam::Vec2::splat(1.0));
    let empty = points.is_empty();
    move |p: glam::Vec3| {
        if empty {
            return [0.5, 0.5];
        }
        let n = (p.truncate() - min) / span;
        [0.1 + n.x * 0.8, 0.9 - n.y * 0.8]
    }
}

/// Fills the limbo map name, briefing, spawn pins, and objective markers. Player selections
/// (team, class, weapon, spawn) stay owned by the limbo UI.
pub fn apply_limbo(limbo: &mut LimboViewModel, state: &CGameState) {
    limbo.map_name.clone_from(&state.match_info.map_name);
    limbo.map_briefing.clone_from(&state.match_info.map_message);

    let points: Vec<glam::Vec3> = state
        .spawn_points
        .values()
        .filter_map(|s| s.origin)
        .chain(state.objectives.values().map(|o| o.origin))
        .collect();
    let project = command_map_projector(&points);

    limbo.spawn_points = state
        .spawn_points
        .values()
        .filter(|s| s.active)
        .map(|s| SpawnPointPin {
            // `SpawnPointInfo::index` is already the 1-based `setspawnpt` number (`0` = auto).
            id: u32::from(s.index),
            name: s.name.clone(),
            norm_pos: s.origin.map_or([0.5, 0.5], &project),
            team: ui_team(s.team),
        })
        .collect();
    limbo.markers = state
        .objectives
        .values()
        .map(|o| MapMarker {
            label: o.name.clone(),
            norm_pos: project(o.origin),
            kind: MapMarkerKind::Objective,
            team: ui_team(o.owner),
        })
        .collect();
}
