use etgold_cvar::CmdArgs;
use etgold_physics::STAT_PLAYER_CLASS;

use super::{is_player_alive_for_territory, sanitize_territory_text};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::server::snapshots::team_from_player_state;
use crate::server::{DedicatedServer, FORWARD_SPAWN_COMMAND_STEP_PCT, FORWARD_SPAWN_WORK_RADIUS};
use crate::territory::{SpawnOptionKind, TerritorySpawnChoice};
use crate::vehicles::PC_ENGINEER;

/// Spawn ID offset reserved for territory forward spawns (`65..=128`, matching client Limbo).
const TERRITORY_FORWARD_SPAWN_ID_BASE: usize = etgold_net::TERRITORY_FORWARD_SPAWN_ID_BASE as usize;
/// Spawn ID offset reserved for territory squad rally points (`129..=192`, matching client Limbo).
const TERRITORY_RALLY_SPAWN_ID_BASE: usize = etgold_net::TERRITORY_RALLY_SPAWN_ID_BASE as usize;

impl DedicatedServer {
    pub(in crate::server) fn handle_territory_setspawnpt(
        &mut self,
        slot_idx: usize,
        args: &CmdArgs,
    ) {
        let cid = slot_idx as i32;
        if args.argc() < 2 {
            self.state.send_server_command(
                cid,
                "cpm \"Usage: setspawnpt <0|region_id|index|forward|rally>\"",
            );
            return;
        }
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if team == EntityTeam::Neutral {
            self.state
                .send_server_command(cid, "cpm \"Join a team before selecting a spawn point.\"");
            return;
        }
        let target = args.argv(1).trim();
        let level_time_ms = self.state.level_time_ms;
        let Some(engine) = self.territory_engine.as_ref() else {
            return;
        };
        let available = engine.available_spawns_for_player(cid, team, level_time_ms);

        enum SpawnDecision {
            Selected(TerritorySpawnChoice, u8, String),
            ClearAuto,
            Rejected(String),
        }

        let region_spawn_id = |r_idx: usize| -> u8 { (r_idx + 1).min(64) as u8 };
        let forward_spawn_id_wire =
            |r_idx: usize| -> u8 { (TERRITORY_FORWARD_SPAWN_ID_BASE + r_idx).min(128) as u8 };
        let rally_spawn_id_wire = |ft_id: u16| -> u8 {
            engine
                .rally_points()
                .get(&ft_id)
                .and_then(|r| r.region_idx)
                .map_or(TERRITORY_RALLY_SPAWN_ID_BASE, |idx| {
                    (TERRITORY_RALLY_SPAWN_ID_BASE + idx).min(192)
                }) as u8
        };

        let decision = if target == "0"
            || target.eq_ignore_ascii_case("auto")
            || target.eq_ignore_ascii_case("default")
        {
            SpawnDecision::ClearAuto
        } else if target.eq_ignore_ascii_case("rally")
            || target.eq_ignore_ascii_case("r")
            || target.eq_ignore_ascii_case("squad")
        {
            if let Some(fireteam_id) = available.iter().find_map(|opt| match opt.kind {
                SpawnOptionKind::SquadRally { fireteam_id } => Some(fireteam_id),
                _ => None,
            }) {
                SpawnDecision::Selected(
                    TerritorySpawnChoice::SquadRally,
                    rally_spawn_id_wire(fireteam_id),
                    "Spawn point set to Squad Rally.".to_owned(),
                )
            } else {
                let blocked = engine
                    .fireteams
                    .fireteam_of(cid)
                    .and_then(|ft| engine.rally_points().get(&ft.id))
                    .is_some_and(|r| r.enemy_blocked);
                let reason = if blocked {
                    "Squad rally point is blocked by nearby enemies."
                } else {
                    "No active squad rally point available."
                };
                SpawnDecision::Rejected(reason.to_owned())
            }
        } else if target.eq_ignore_ascii_case("forward")
            || target.eq_ignore_ascii_case("fspawn")
            || target.eq_ignore_ascii_case("fs")
        {
            if let Some(SpawnOptionKind::ForwardSpawn {
                forward_spawn_id,
                region_idx,
            }) = available.iter().find_map(|opt| {
                matches!(opt.kind, SpawnOptionKind::ForwardSpawn { .. }).then_some(opt.kind)
            }) {
                SpawnDecision::Selected(
                    TerritorySpawnChoice::ForwardSpawn(forward_spawn_id),
                    forward_spawn_id_wire(region_idx),
                    "Spawn point set to Forward Spawn.".to_owned(),
                )
            } else {
                let has_cutoff_fs = engine.forward_spawns().values().any(|fs| {
                    fs.constructed
                        && fs.team == team
                        && !engine.can_spawn_in_region(team, fs.region_idx)
                });
                let msg = if has_cutoff_fs {
                    "Cannot spawn at forward spawn: region is cut off from HQ!"
                } else {
                    "No constructed forward spawn available."
                };
                SpawnDecision::Rejected(msg.to_owned())
            }
        } else if let Some(r_idx) = engine.region_index(target) {
            let region = &engine.regions()[r_idx];
            let r_name = sanitize_territory_text(&region.name);
            if region.owner != team {
                SpawnDecision::Rejected(format!(
                    "Cannot spawn in {r_name}: not controlled by your team."
                ))
            } else if !region.supplied {
                SpawnDecision::Rejected(format!(
                    "Cannot spawn in {r_name}: region is cut off from HQ!"
                ))
            } else if let Some(fs_id) = available.iter().find_map(|opt| match opt.kind {
                SpawnOptionKind::ForwardSpawn {
                    forward_spawn_id,
                    region_idx,
                } if region_idx == r_idx => Some(forward_spawn_id),
                _ => None,
            }) {
                SpawnDecision::Selected(
                    TerritorySpawnChoice::ForwardSpawn(fs_id),
                    forward_spawn_id_wire(r_idx),
                    format!("Spawn point set to {r_name} forward spawn."),
                )
            } else if available.iter().any(|opt| {
                matches!(
                    opt.kind,
                    SpawnOptionKind::RegionSpawn { region_idx } if region_idx == r_idx
                )
            }) {
                SpawnDecision::Selected(
                    TerritorySpawnChoice::Region(r_idx),
                    region_spawn_id(r_idx),
                    format!("Spawn point set to {r_name}."),
                )
            } else {
                SpawnDecision::Rejected(format!("No spawn points available in {r_name}."))
            }
        } else if let Ok(one_based) = target.parse::<usize>()
            && one_based >= 1
        {
            if let Some(opt) = available.get(one_based - 1) {
                match opt.kind {
                    SpawnOptionKind::RegionSpawn { region_idx } => {
                        let r_name = sanitize_territory_text(&engine.regions()[region_idx].name);
                        SpawnDecision::Selected(
                            TerritorySpawnChoice::Region(region_idx),
                            region_spawn_id(region_idx),
                            format!("Spawn point set to {r_name}."),
                        )
                    }
                    SpawnOptionKind::ForwardSpawn {
                        forward_spawn_id,
                        region_idx,
                    } => {
                        let r_name = sanitize_territory_text(&engine.regions()[region_idx].name);
                        SpawnDecision::Selected(
                            TerritorySpawnChoice::ForwardSpawn(forward_spawn_id),
                            forward_spawn_id_wire(region_idx),
                            format!("Spawn point set to {r_name} forward spawn."),
                        )
                    }
                    SpawnOptionKind::SquadRally { fireteam_id } => SpawnDecision::Selected(
                        TerritorySpawnChoice::SquadRally,
                        rally_spawn_id_wire(fireteam_id),
                        "Spawn point set to Squad Rally.".to_owned(),
                    ),
                }
            } else if let Some(region) = engine.region(one_based - 1) {
                let r_name = sanitize_territory_text(&region.name);
                if region.owner == team && !region.supplied {
                    SpawnDecision::Rejected(format!(
                        "Cannot spawn in {r_name}: region is cut off from HQ!"
                    ))
                } else if region.owner != team {
                    SpawnDecision::Rejected(format!(
                        "Cannot spawn in {r_name}: not controlled by your team."
                    ))
                } else {
                    SpawnDecision::Rejected(format!("No spawn points available in {r_name}."))
                }
            } else {
                SpawnDecision::Rejected(format!("Unknown spawn point '{one_based}'."))
            }
        } else {
            SpawnDecision::Rejected(format!(
                "Unknown spawn point '{}'.",
                sanitize_territory_text(target)
            ))
        };

        match decision {
            SpawnDecision::Selected(choice, spawn_id, msg) => {
                self.territory_selected_spawns.insert(slot_idx, choice);
                self.sync_territory_clients_state();
                self.state
                    .send_server_command(cid, &format!("getspawnpt {spawn_id} 0 0"));
                self.state
                    .send_server_command(cid, &format!("cpm \"{msg}\""));
            }
            SpawnDecision::ClearAuto => {
                self.territory_selected_spawns.remove(&slot_idx);
                self.sync_territory_clients_state();
                self.state.send_server_command(cid, "getspawnpt 0 0 0");
                self.state
                    .send_server_command(cid, "cpm \"Spawn point set to auto.\"");
            }
            SpawnDecision::Rejected(msg) => {
                self.state
                    .send_server_command(cid, &format!("cpm \"{msg}\""));
            }
        }
    }

    pub(in crate::server) fn handle_territory_rally(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if !is_player_alive_for_territory(&ps) || team == EntityTeam::Neutral {
            self.state.send_server_command(
                cid,
                "cpm \"You must be alive on a team to deploy a rally point.\"",
            );
            return;
        }
        self.populate_territory_players_scratch();
        let level_time_ms = self.state.level_time_ms;
        let result = {
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(r_idx) = engine.region_at_position(ps.origin) else {
                self.state.send_server_command(
                    cid,
                    "cpm \"Cannot deploy rally point: move inside a friendly supplied region.\"",
                );
                return;
            };
            let region = &engine.regions()[r_idx];
            if region.owner != team {
                self.state.send_server_command(
                    cid,
                    "cpm \"Cannot deploy rally point: region is not controlled by your team.\"",
                );
                return;
            }
            if !region.supplied {
                self.state.send_server_command(
                    cid,
                    "cpm \"Cannot deploy rally point: region is cut off from HQ!\"",
                );
                return;
            }
            engine.place_squad_rally_point(
                cid,
                ps.origin,
                ps.viewangles.y,
                level_time_ms,
                &self.territory_players_scratch,
            )
        };
        match result {
            Ok(_) => {
                self.flush_territory_events_and_configstrings();
                self.hosts.active_mut().award_xp(
                    cid,
                    0,
                    3.0,
                    "deploying a rally point",
                    &mut self.state,
                );
                self.state
                    .send_server_command(cid, "cpm \"Squad rally point deployed!\"");
            }
            Err(err) => {
                let msg = sanitize_territory_text(&err.to_string());
                self.state
                    .send_server_command(cid, &format!("cpm \"{msg}\""));
            }
        }
    }

    pub(in crate::server) fn handle_territory_construct_spawn(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if !is_player_alive_for_territory(&ps) || team == EntityTeam::Neutral {
            self.state.send_server_command(
                cid,
                "cpm \"You must be alive on a team to construct a forward spawn.\"",
            );
            return;
        }
        let is_engineer = i32::from(ps.stats[STAT_PLAYER_CLASS]) == PC_ENGINEER;
        let Some(engine) = self.territory_engine.as_mut() else {
            return;
        };
        let Some(r_idx) = engine.region_at_position(ps.origin) else {
            self.state.send_server_command(
                cid,
                "cpm \"Move inside a friendly supplied region to build a forward spawn.\"",
            );
            return;
        };
        let existing = engine
            .forward_spawns()
            .values()
            .find(|fs| fs.region_idx == r_idx && fs.team == team)
            .map(|fs| (fs.id, fs.origin, fs.constructed, fs.health, fs.max_health));

        if let Some((fs_id, origin, constructed, health, max_health)) = existing {
            if constructed && health >= max_health {
                self.state.send_server_command(
                    cid,
                    "cpm \"This region already has an active forward spawn.\"",
                );
                return;
            }
            if origin.distance(ps.origin) > FORWARD_SPAWN_WORK_RADIUS {
                self.state.send_server_command(
                    cid,
                    "cpm \"Move closer to the forward spawn to build or repair it.\"",
                );
                return;
            }
            match engine.contribute_forward_spawn_build(
                fs_id,
                team,
                is_engineer,
                FORWARD_SPAWN_COMMAND_STEP_PCT,
            ) {
                Ok(now_built) => {
                    let pct = engine
                        .forward_spawns()
                        .get(&fs_id)
                        .map_or(100, |fs| fs.build_progress.round() as i32);
                    self.flush_territory_events_and_configstrings();
                    if now_built {
                        self.hosts.active_mut().award_xp(
                            cid,
                            1,
                            5.0,
                            "building a forward spawn",
                            &mut self.state,
                        );
                        self.state
                            .send_server_command(cid, "cpm \"Forward spawn completed!\"");
                    } else {
                        self.state.send_server_command(
                            cid,
                            &format!("cpm \"Forward spawn progress: {pct}%.\""),
                        );
                    }
                }
                Err(err) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
            }
            return;
        }

        match engine.start_forward_spawn(team, r_idx, ps.origin, ps.viewangles.y, is_engineer) {
            Ok(fs_id) => {
                let built = engine
                    .contribute_forward_spawn_build(
                        fs_id,
                        team,
                        is_engineer,
                        FORWARD_SPAWN_COMMAND_STEP_PCT,
                    )
                    .unwrap_or(false);
                self.flush_territory_events_and_configstrings();
                if built {
                    self.hosts.active_mut().award_xp(
                        cid,
                        1,
                        5.0,
                        "building a forward spawn",
                        &mut self.state,
                    );
                    self.state
                        .send_server_command(cid, "cpm \"Forward spawn completed!\"");
                } else {
                    self.state.send_server_command(
                        cid,
                        "cpm \"Forward spawn started (25%). Use pliers or construct_spawn.\"",
                    );
                }
            }
            Err(err) => {
                let msg = sanitize_territory_text(&err.to_string());
                self.state
                    .send_server_command(cid, &format!("cpm \"{msg}\""));
            }
        }
    }

    pub(in crate::server) fn handle_territory_sabotage(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if !is_player_alive_for_territory(&ps) || team == EntityTeam::Neutral {
            return;
        }
        self.apply_territory_explosion(cid, team, ps.origin, FORWARD_SPAWN_WORK_RADIUS, 300);
        self.flush_territory_events_and_configstrings();
    }
}
