mod commands;
mod fireteam;

pub(super) use fireteam::AUTO_SQUAD_INTERVAL_MS;

use etgold_bsp::EgwManifest;
use etgold_cvar::CmdArgs;
use etgold_net::PlayerState;
use etgold_physics::{PmFlags, PmType, STAT_HEALTH, STAT_PLAYER_CLASS};
use glam::Vec3;

use super::engine_bridge::ServerState;
use super::snapshots::team_from_player_state;
use super::{
    CS_INTERMISSION, CS_INTERMISSION_START_TIME, CS_LEVEL_START_TIME, CS_MULTI_MAPWINNER,
    CS_WOLFINFO, FORWARD_SPAWN_BUILD_PCT_PER_SEC, FORWARD_SPAWN_WORK_RADIUS,
    TERRITORY_INTERMISSION_DURATION_MS, TERRITORY_INTERMISSION_READY_DELAY_MS,
};
use crate::client::ClientSlotState;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::territory::{
    DEFAULT_TERRITORY_SMOOTH_CONFIGSTRING_INTERVAL_MS, MatchOutcome, PlayerPresence,
    SpawnOptionKind, TerritoryClientSync, TerritoryConfig, TerritoryEngine, TerritoryEvent,
    TerritoryMode, WinReason,
};
use crate::vehicles::PC_ENGINEER;
use crate::world_bounds::{BoundsPlayerObservation, WorldBoundsEvent};

impl super::DedicatedServer {
    pub(super) fn init_territory_engine_if_applicable(
        &mut self,
        egw_manifest: Option<&EgwManifest>,
        map_name: &str,
    ) {
        let Some(manifest) = egw_manifest else {
            return;
        };
        if manifest.territories.is_empty() {
            return;
        }
        // `.egw` maps that author `[[territory]]` regions (such as `ironvalley`) default to
        // Territory mode when voted in from Classic gametypes (e.g. Objective `2`), while still
        // honoring explicit Territory / Frontline / Conquest `g_gametype` settings (`7..=9`).
        let mode = TerritoryMode::from_gametype(self.state.config.gametype)
            .unwrap_or(TerritoryMode::Territory);
        let mut territory_cfg = TerritoryConfig::default();
        if let Some(tl_mins) = self
            .state
            .cvars
            .get_str("timelimit")
            .and_then(|s| s.trim().parse::<f32>().ok())
            && tl_mins.is_finite()
            && tl_mins >= 0.0
        {
            territory_cfg.time_limit_ms = (tl_mins * 60_000.0).round() as i32;
        }
        match TerritoryEngine::from_egw_manifest(manifest, mode, territory_cfg) {
            Ok(mut engine) => {
                engine.ground_synthesized_capture_points(self.state.world.collision());
                let level_time_ms = self.state.level_time_ms;
                self.territory_intermission = false;
                self.territory_match_started = false;
                self.territory_intermission_ready.clear();
                self.territory_selected_spawns.clear();
                self.state.clear_territory_client_syncs();
                self.state.pending_territory_host_events.clear();
                self.state
                    .set_configstring(CS_LEVEL_START_TIME, &level_time_ms.to_string());
                self.state.set_configstring(CS_INTERMISSION, "0");
                self.state.set_configstring(CS_MULTI_MAPWINNER, r"\w\-1");
                self.state.set_configstring(CS_INTERMISSION_START_TIME, "0");
                // `gamestate` / `CS_WOLFINFO` belong to the game host's round flow (warmup,
                // countdown, `GS_PLAYING`); the territory match waits for `GS_PLAYING` below.
                for (idx, val) in engine.encode_configstrings(level_time_ms) {
                    self.state.set_configstring(idx, &val);
                }
                engine.mark_configstrings_encoded(level_time_ms);
                tracing::info!(
                    map = map_name,
                    mode = mode.display_name(),
                    regions = engine.regions().len(),
                    links = engine.links().len(),
                    "initialized territory engine from .egw manifest"
                );
                self.territory_manifest = Some(manifest.clone());
                self.territory_engine = Some(engine);
                self.publish_fireteam_configstrings();
                self.sync_territory_clients_state();
            }
            Err(err) => {
                tracing::warn!(
                    map = map_name,
                    mode = mode.display_name(),
                    %err,
                    "failed to initialize territory engine from .egw manifest"
                );
            }
        }
    }

    pub(super) fn populate_territory_players_scratch(&mut self) {
        let level_time_ms = self.state.level_time_ms;
        self.territory_players_scratch.clear();
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            let Some(client) = slot.as_ref() else {
                continue;
            };
            if client.state != ClientSlotState::Active {
                continue;
            }
            let cid = slot_idx as i32;
            let owned;
            let ps = if let Some(ps) = self.hosts.active().client_player_state_ref(cid) {
                ps
            } else {
                owned = self.hosts.active().client_player_state(cid);
                &owned
            };
            let team = team_from_player_state(ps);
            let alive = is_player_alive_for_territory(ps);
            let (last_input_ms, _) = *self
                .territory_last_input
                .entry(slot_idx)
                .or_insert((level_time_ms, client.last_usercmd.angles));
            self.territory_players_scratch.push(PlayerPresence {
                client_num: slot_idx as i32,
                team,
                origin: ps.origin,
                alive,
                last_input_ms,
            });
        }
    }

    pub(super) fn maybe_accelerate_territory_intermission_restart(&mut self) {
        if !self.territory_intermission {
            return;
        }
        let mut connected = 0usize;
        let mut active_humans = 0usize;
        let mut ready_humans = 0usize;
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            let Some(client) = slot.as_ref() else {
                continue;
            };
            if !ServerState::is_live_client_state(client.state) {
                continue;
            }
            connected += 1;
            // g_main.c:CheckIntermissionExit: only playing humans vote with `imready`;
            // spectators and bots never hold the debriefing up.
            if client.is_bot {
                continue;
            }
            let cid = slot_idx as i32;
            let owned;
            let ps = if let Some(ps) = self.hosts.active().client_player_state_ref(cid) {
                ps
            } else {
                owned = self.hosts.active().client_player_state(cid);
                &owned
            };
            if team_from_player_state(ps) == EntityTeam::Neutral {
                continue;
            }
            active_humans += 1;
            if self.territory_intermission_ready.contains(&slot_idx) {
                ready_humans += 1;
            }
        }
        // An empty server rotates at once; otherwise once enough playing humans are READY
        // (matching `g_intermissionReadyPercent`, default 100%, just like `round.rs` and Classic).
        let ready_percent = self
            .state
            .cvars
            .get_str("g_intermissionReadyPercent")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(100.0)
            .clamp(0.0, 100.0);
        let enough_ready = active_humans > 0
            && 100.0 * (ready_humans as f32 / active_humans as f32) >= ready_percent;
        if connected == 0 || enough_ready {
            let soon = self
                .state
                .level_time_ms
                .saturating_add(TERRITORY_INTERMISSION_READY_DELAY_MS);
            self.restart_time_ms = Some(self.restart_time_ms.map_or(soon, |cur| cur.min(soon)));
        }
    }

    pub(super) fn tick_territory(&mut self, dt_ms: i32) {
        if self.territory_engine.is_none() || dt_ms <= 0 {
            return;
        }
        if self.territory_intermission {
            self.maybe_accelerate_territory_intermission_restart();
            return;
        }
        self.apply_territory_host_events();
        let level_time_ms = self.state.level_time_ms;
        self.populate_territory_players_scratch();
        let has_team_player = self
            .territory_players_scratch
            .iter()
            .any(|p| p.team != EntityTeam::Neutral);
        if !has_team_player {
            // Do not advance the match clock while waiting for players to join a team, so an
            // empty or spectator-only server never times out into a draw intermission.
            self.sync_territory_clients_from_scratch();
            return;
        }
        if !self.territory_match_started {
            // The game host runs ET's warmup and countdown (`CheckWolfMP`); the territory
            // match clock starts with `GS_PLAYING` after the countdown's `map_restart`. Until
            // then host events and capture-state changes still flush.
            if self
                .state
                .cvars
                .get_i32("gamestate")
                .is_some_and(|gs| gs != 0)
            {
                self.flush_territory_events_and_configstrings_inner(true);
                return;
            }
            self.territory_match_started = true;
            // Small-population layout (`min_players`): evaluated once per round, counting every
            // connected human and bot (players still loading after a map change included).
            let population = self
                .state
                .clients
                .iter()
                .flatten()
                .filter(|c| ServerState::is_live_client_state(c.state))
                .count();
            if let Some(engine) = self.territory_engine.as_mut() {
                engine.apply_min_players(population);
            }
            self.state
                .set_configstring(CS_LEVEL_START_TIME, &level_time_ms.to_string());
        }
        if let Some(engine) = self.territory_engine.as_mut() {
            engine.tick(level_time_ms, dt_ms, &self.territory_players_scratch);
        }
        self.flush_territory_events_and_configstrings_inner(true);
    }

    pub(super) fn tick_world_bounds(&mut self, dt_ms: i32) {
        if !self
            .world_bounds
            .policy()
            .is_some_and(|p| p.mode.enforces_out_of_bounds())
            || dt_ms <= 0
        {
            return;
        }
        let intermission = self.territory_intermission
            || self.state.get_configstring(CS_INTERMISSION).trim() == "1";

        self.world_bounds_players_scratch.clear();
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            let Some(client) = slot.as_ref() else {
                continue;
            };
            if client.state != ClientSlotState::Active {
                continue;
            }
            let cid = slot_idx as i32;
            let owned;
            let ps = if let Some(ps) = self.hosts.active().client_player_state_ref(cid) {
                ps
            } else {
                owned = self.hosts.active().client_player_state(cid);
                &owned
            };
            let spectator = is_player_spectator(ps);
            let alive = !spectator && is_player_alive_for_territory(ps);
            self.world_bounds_players_scratch
                .push(BoundsPlayerObservation {
                    client_num: cid,
                    origin: ps.origin,
                    alive,
                    spectator,
                });
        }
        let vehicles = self.hosts.active().bounds_vehicle_observations();
        let events = self.world_bounds.tick(
            dt_ms,
            intermission,
            &self.world_bounds_players_scratch,
            &vehicles,
        );
        let level_time_ms = self.state.level_time_ms;
        for event in events {
            match event {
                WorldBoundsEvent::WarnPlayer {
                    client_num,
                    centerprint_cmd,
                    ..
                }
                | WorldBoundsEvent::ClearPlayerWarning {
                    client_num,
                    centerprint_cmd,
                } => {
                    self.state.send_server_command(client_num, &centerprint_cmd);
                }
                WorldBoundsEvent::KillPlayer { client_num, reason } => {
                    self.state
                        .send_server_command(client_num, &format!("cp \"^1Killed: {reason}\""));
                    let killed = self.hosts.active_mut().enforce_out_of_bounds_kill(
                        client_num,
                        level_time_ms,
                        &mut self.state,
                    );
                    if !killed {
                        self.state.cmd_args = CmdArgs::tokenize("kill");
                        let _ = self
                            .hosts
                            .active_mut()
                            .client_command(client_num, &mut self.state);
                    }
                }
                WorldBoundsEvent::EjectAndDestroyVehicle {
                    vehicle_id,
                    occupant_clients,
                    reason,
                } => {
                    for occ in occupant_clients {
                        self.state.send_server_command(
                            occ,
                            &format!("cp \"^1Vehicle destroyed: {reason}\""),
                        );
                    }
                    let _ = self.hosts.active_mut().enforce_out_of_bounds_vehicle(
                        vehicle_id,
                        level_time_ms,
                        &mut self.state,
                    );
                }
            }
        }
    }

    pub(super) fn seed_initial_territory_sync_for_client(&mut self, slot_idx: usize) {
        let Some(engine) = self.territory_engine.as_mut() else {
            return;
        };
        // Bots already know their team: seeding them by slot parity sent half of each bot team
        // to the enemy HQ (the bot's immediate `team` command spawns at this preferred spawn).
        let bot_team = self
            .bot_runtime
            .manager
            .agent(slot_idx)
            .map(|a| a.team.to_entity_team())
            .filter(|t| *t != EntityTeam::Neutral);
        let team = match bot_team {
            Some(team) => team,
            None if slot_idx.is_multiple_of(2) => EntityTeam::Axis,
            None => EntityTeam::Allies,
        };
        let level_time_ms = self.state.level_time_ms;
        let rally_opt = engine.active_rally_spawn_for_player(slot_idx as i32, team, level_time_ms);
        let first_spawn = engine
            .team_base_spawns(team)
            .first()
            .copied()
            .or(rally_opt)
            .map(|opt| {
                let is_rally = matches!(opt.kind, SpawnOptionKind::SquadRally { .. });
                (opt.origin, opt.yaw_deg, is_rally)
            });
        self.state.set_territory_client_sync(
            slot_idx as i32,
            TerritoryClientSync {
                supplied: true,
                preferred_spawn: first_spawn,
            },
        );
    }

    pub(super) fn sync_territory_clients_from_scratch(&mut self) {
        let Some(engine) = self.territory_engine.as_mut() else {
            return;
        };
        let level_time_ms = self.state.level_time_ms;
        for player in &self.territory_players_scratch {
            let slot_idx = player.client_num as usize;
            let selected = self.territory_selected_spawns.get(&slot_idx).copied();
            let sync = engine.resolve_client_sync_cached(
                player.client_num,
                player.team,
                player.origin,
                level_time_ms,
                selected,
            );
            self.state
                .set_territory_client_sync(player.client_num, sync);
        }
    }

    pub(super) fn sync_territory_clients_state(&mut self) {
        if self.territory_engine.is_none() {
            return;
        }
        self.populate_territory_players_scratch();
        self.sync_territory_clients_from_scratch();
    }

    pub(super) fn flush_territory_events_and_configstrings(&mut self) {
        self.flush_territory_events_and_configstrings_inner(false);
    }

    fn flush_territory_events_and_configstrings_inner(&mut self, use_scratch: bool) {
        let level_time_ms = self.state.level_time_ms;
        let (events, encoded) = if let Some(engine) = self.territory_engine.as_mut() {
            (
                engine.drain_events(),
                engine.encode_configstrings_if_dirty(
                    level_time_ms,
                    DEFAULT_TERRITORY_SMOOTH_CONFIGSTRING_INTERVAL_MS,
                ),
            )
        } else {
            return;
        };
        for event in &events {
            // Suppress redundant capture-point popups when the region itself flipped in the same
            // tick; the `RegionOwnerChanged` notification already announces the capture.
            if let TerritoryEvent::CapturePointFlipped { region_idx, .. } = *event
                && events.iter().any(|e| {
                    matches!(
                        e,
                        TerritoryEvent::RegionOwnerChanged { region_idx: r, .. }
                            if *r == region_idx
                    )
                })
            {
                continue;
            }
            self.broadcast_territory_event(event);
        }
        if let Some(encoded) = encoded {
            for (idx, val) in encoded {
                self.state.set_configstring(idx, &val);
            }
        }
        if use_scratch {
            self.sync_territory_clients_from_scratch();
        } else {
            self.sync_territory_clients_state();
        }
    }

    fn broadcast_territory_event(&mut self, event: &TerritoryEvent) {
        let region_name = |idx: usize| -> String {
            self.territory_engine
                .as_ref()
                .and_then(|e| e.region(idx))
                .map_or_else(
                    || format!("Region {}", idx + 1),
                    |r| sanitize_territory_text(&r.name),
                )
        };
        match *event {
            TerritoryEvent::CapturePointFlipped {
                region_idx,
                point_idx,
                new_owner,
                ..
            } => {
                let r_name = region_name(region_idx);
                let (is_single_point, pt_name) = self
                    .territory_engine
                    .as_ref()
                    .and_then(|e| e.region(region_idx))
                    .map_or_else(
                        || (false, "Point".to_owned()),
                        |r| {
                            let name = r.capture_points.get(point_idx).map_or_else(
                                || "Point".to_owned(),
                                |p| sanitize_territory_text(&p.name),
                            );
                            (r.capture_points.len() <= 1, name)
                        },
                    );
                let msg = if new_owner == EntityTeam::Neutral {
                    if is_single_point {
                        format!("{r_name} was neutralized!")
                    } else {
                        format!("{r_name} ({pt_name}) was neutralized!")
                    }
                } else if is_single_point {
                    format!("{} secured {r_name}!", territory_team_label(new_owner))
                } else {
                    format!(
                        "{} captured {pt_name} in {r_name}!",
                        territory_team_label(new_owner)
                    )
                };
                self.state
                    .send_server_command(-1, &format!("cpm \"{msg}\""));
                if new_owner != EntityTeam::Neutral {
                    let cappers: Vec<i32> = self
                        .territory_engine
                        .as_ref()
                        .and_then(|e| e.region(region_idx))
                        .and_then(|r| r.capture_points.get(point_idx))
                        .map(|pt| {
                            self.territory_players_scratch
                                .iter()
                                .filter(|p| {
                                    p.alive && p.team == new_owner && pt.contains_point(p.origin)
                                })
                                .map(|p| p.client_num)
                                .collect()
                        })
                        .unwrap_or_default();
                    for cid in cappers {
                        self.hosts.active_mut().award_xp(
                            cid,
                            0,
                            5.0,
                            "capturing a control point",
                            &mut self.state,
                        );
                    }
                }
            }
            TerritoryEvent::RegionOwnerChanged {
                region_idx,
                old_owner,
                new_owner,
            } => {
                let r_name = region_name(region_idx);
                if new_owner == EntityTeam::Neutral {
                    self.state
                        .send_server_command(-1, &format!("cpm \"{r_name} is now neutral!\""));
                    self.state
                        .send_server_command(-1, &format!("cp \"{r_name} neutralized!\""));
                } else {
                    let new_lbl = territory_team_label(new_owner);
                    let cpm_msg = if old_owner != EntityTeam::Neutral {
                        format!(
                            "{new_lbl} captured {r_name} from {}!",
                            territory_team_label(old_owner)
                        )
                    } else {
                        format!("{new_lbl} captured {r_name}!")
                    };
                    self.state
                        .send_server_command(-1, &format!("cpm \"{cpm_msg}\""));
                    self.state
                        .send_server_command(-1, &format!("cp \"{new_lbl} captured {r_name}!\""));
                    let cappers: Vec<i32> = self
                        .territory_engine
                        .as_ref()
                        .and_then(|e| e.region(region_idx))
                        .map(|r| {
                            self.territory_players_scratch
                                .iter()
                                .filter(|p| {
                                    p.alive && p.team == new_owner && r.contains_point(p.origin)
                                })
                                .map(|p| p.client_num)
                                .collect()
                        })
                        .unwrap_or_default();
                    for cid in cappers {
                        self.hosts.active_mut().award_xp(
                            cid,
                            0,
                            5.0,
                            "capturing a sector",
                            &mut self.state,
                        );
                    }
                }
            }
            TerritoryEvent::RegionCutOff { region_idx, team } => {
                let r_name = region_name(region_idx);
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!(
                        "cpm \"{team_lbl}'s {r_name} is cut off from HQ! \
                         Spawns and resupply disabled.\""
                    ),
                );
                self.state
                    .send_server_command(-1, &format!("cp \"{r_name} cut off from HQ!\""));
            }
            TerritoryEvent::RegionReconnected { region_idx, team } => {
                let r_name = region_name(region_idx);
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!(
                        "cpm \"{team_lbl}'s {r_name} reconnected to HQ! \
                         Spawns and resupply restored.\""
                    ),
                );
            }
            TerritoryEvent::ForwardSpawnConstructed {
                region_idx, team, ..
            } => {
                let r_name = region_name(region_idx);
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!("cpm \"{team_lbl} constructed a forward spawn in {r_name}!\""),
                );
                self.state.send_server_command(
                    -1,
                    &format!("cp \"{team_lbl} forward spawn built in {r_name}!\""),
                );
            }
            TerritoryEvent::ForwardSpawnDestroyed {
                region_idx, team, ..
            } => {
                let r_name = region_name(region_idx);
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!("cpm \"{team_lbl}'s forward spawn in {r_name} was destroyed!\""),
                );
                self.state.send_server_command(
                    -1,
                    &format!("cp \"{team_lbl} forward spawn destroyed!\""),
                );
            }
            TerritoryEvent::RallyPointPlaced { fireteam_id, team } => {
                let team_lbl = territory_team_label(team);
                let ft_name = self
                    .territory_engine
                    .as_ref()
                    .and_then(|e| e.fireteams.get(fireteam_id))
                    .map_or_else(
                        || format!("#{fireteam_id}"),
                        |ft| sanitize_territory_text(&ft.name),
                    );
                self.state.send_server_command(
                    -1,
                    &format!("cpm \"{team_lbl} squad {ft_name} deployed a rally point!\""),
                );
            }
            TerritoryEvent::RallyPointRemoved { fireteam_id, team } => {
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!("cpm \"{team_lbl} squad #{fireteam_id} rally point removed.\""),
                );
            }
            TerritoryEvent::MatchEnded(outcome) => {
                self.apply_territory_match_ended(outcome);
            }
        }
    }

    pub(super) fn apply_territory_match_ended(&mut self, outcome: MatchOutcome) {
        self.territory_intermission = true;
        self.territory_intermission_ready.clear();
        let winner_cs = match outcome.winner {
            Some(EntityTeam::Axis) => r"\w\0",
            Some(EntityTeam::Allies) => r"\w\1",
            _ => r"\w\-1",
        };
        self.state.set_configstring(CS_MULTI_MAPWINNER, winner_cs);
        self.state.set_configstring(CS_INTERMISSION, "1");
        self.state.set_configstring(CS_WOLFINFO, r"\gamestate\3");
        let intermission_secs = self
            .state
            .cvars
            .get_i32("g_intermissionTime")
            .unwrap_or(TERRITORY_INTERMISSION_DURATION_MS / 1_000)
            .clamp(0, 600);
        let intermission_duration_ms = intermission_secs.saturating_mul(1_000);
        // Shift `CS_INTERMISSION_START_TIME` so the client's fixed 60s debriefing countdown
        // aligns with `g_intermissionTime` (matching `g_main.c:BeginIntermission` / `round.rs`).
        let cs_start_time = if intermission_secs > 0 {
            self.state
                .level_time_ms
                .saturating_sub(60_000i32.saturating_sub(intermission_duration_ms))
        } else {
            self.state.level_time_ms
        };
        self.state
            .set_configstring(CS_INTERMISSION_START_TIME, &cs_start_time.to_string());
        let _ = self.state.cvars.force_set("gamestate", "3");
        // Schedule automatic round rotation/restart when `g_intermissionTime` expires.
        let auto_restart_at = self
            .state
            .level_time_ms
            .saturating_add(intermission_duration_ms);
        self.restart_time_ms = Some(
            self.restart_time_ms
                .map_or(auto_restart_at, |cur| cur.min(auto_restart_at)),
        );
        let reason_str = match outcome.reason {
            WinReason::EnemyHqCaptured => "Enemy HQ captured",
            WinReason::DominanceHold => "Dominance hold",
            WinReason::TicketsExhausted => "Tickets exhausted",
            WinReason::TimeLimit => "Time limit reached",
        };
        let msg = match outcome.winner {
            Some(winner) => format!("{} win! ({reason_str})", territory_team_label(winner)),
            None => format!("Match ended in a draw! ({reason_str})"),
        };
        self.state.send_server_command(-1, &format!("cp \"{msg}\""));
        self.state
            .send_server_command(-1, &format!("cpm \"{msg}\""));
        self.state
            .send_server_command(-1, &format!("print \"{msg}\\n\""));
        self.hosts.active_mut().on_intermission(&mut self.state);
    }

    pub(super) fn apply_territory_host_events(&mut self) {
        let host_events = std::mem::take(&mut self.state.pending_territory_host_events);
        if host_events.is_empty() || self.territory_engine.is_none() {
            return;
        }
        let level_time_ms = self.state.level_time_ms;
        for raw in host_events {
            if let Some(cid_str) = raw.strip_prefix("rally_consumed:")
                && let Ok(cid) = cid_str.parse::<i32>()
                && let Some(engine) = self.territory_engine.as_mut()
            {
                let _ = engine.consume_rally_spawn(cid, level_time_ms);
            } else if let Some(cid_str) = raw.strip_prefix("player_died:")
                && let Ok(cid) = cid_str.parse::<i32>()
            {
                let ps = self.hosts.active().client_player_state(cid);
                let victim_team = team_from_player_state(&ps);
                if let Some(engine) = self.territory_engine.as_mut() {
                    engine.record_player_death(victim_team);
                }
            } else if let Some(rest) = raw.strip_prefix("pliers:") {
                let mut parts = rest.split(':');
                if let (Some(cid), Some(dt_secs)) = (
                    parts.next().and_then(|s| s.parse::<i32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                ) {
                    let ps = self.hosts.active().client_player_state(cid);
                    let team = team_from_player_state(&ps);
                    let alive = is_player_alive_for_territory(&ps);
                    let is_engineer = i32::from(ps.stats[STAT_PLAYER_CLASS]) == PC_ENGINEER;
                    if alive
                        && is_engineer
                        && team != EntityTeam::Neutral
                        && dt_secs > 0.0
                        && let Some(engine) = self.territory_engine.as_mut()
                        && let Some(fs_id) = engine
                            .forward_spawns()
                            .values()
                            .filter(|fs| {
                                fs.team == team
                                    && (!fs.constructed || fs.health < fs.max_health)
                                    && fs.origin.distance(ps.origin) <= FORWARD_SPAWN_WORK_RADIUS
                            })
                            .min_by(|a, b| {
                                a.origin
                                    .distance_squared(ps.origin)
                                    .total_cmp(&b.origin.distance_squared(ps.origin))
                            })
                            .map(|fs| fs.id)
                        && let Ok(true) = engine.contribute_forward_spawn_build(
                            fs_id,
                            team,
                            true,
                            dt_secs * FORWARD_SPAWN_BUILD_PCT_PER_SEC,
                        )
                    {
                        self.hosts.active_mut().award_xp(
                            cid,
                            1,
                            5.0,
                            "building a forward spawn",
                            &mut self.state,
                        );
                    }
                }
            } else if let Some(rest) = raw.strip_prefix("spawn_gate:") {
                // `command_post` objective gates from the Native host (S2).
                if let Some((region_id, open)) = rest.rsplit_once(':')
                    && let Some(engine) = self.territory_engine.as_mut()
                {
                    let _ = engine.set_region_spawn_gate(region_id, open == "1");
                }
            } else if let Some(rest) = raw.strip_prefix("explosion:") {
                let mut parts = rest.split(':');
                if let (Some(cid), Some(x), Some(y), Some(z), Some(radius), Some(damage)) = (
                    parts.next().and_then(|s| s.parse::<i32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<i32>().ok()),
                ) {
                    let ps = self.hosts.active().client_player_state(cid);
                    let attacker_team = team_from_player_state(&ps);
                    self.apply_territory_explosion(
                        cid,
                        attacker_team,
                        Vec3::new(x, y, z),
                        radius,
                        damage,
                    );
                }
            }
        }
    }

    fn apply_territory_explosion(
        &mut self,
        attacker_cid: i32,
        attacker_team: EntityTeam,
        impact: Vec3,
        radius: f32,
        damage: i32,
    ) {
        if attacker_team == EntityTeam::Neutral
            || !impact.is_finite()
            || !radius.is_finite()
            || radius <= 0.0
            || damage <= 0
        {
            return;
        }
        let mut destroyed = 0u32;
        if let Some(engine) = self.territory_engine.as_mut() {
            let r_sq = radius * radius;
            let fs_targets: Vec<u32> = engine
                .forward_spawns()
                .values()
                .filter(|fs| {
                    attacker_team.is_enemy_of(fs.team) && fs.origin.distance_squared(impact) <= r_sq
                })
                .map(|fs| fs.id)
                .collect();
            for fs_id in fs_targets {
                if engine.damage_forward_spawn(fs_id, attacker_team, damage, true) {
                    destroyed += 1;
                }
            }
            let rally_targets: Vec<u16> = engine
                .rally_points()
                .values()
                .filter(|r| {
                    attacker_team.is_enemy_of(r.team) && r.origin.distance_squared(impact) <= r_sq
                })
                .map(|r| r.fireteam_id)
                .collect();
            for ft_id in rally_targets {
                if engine.damage_rally_point(ft_id, attacker_team, damage) {
                    destroyed += 1;
                }
            }
        }
        if destroyed > 0 {
            self.hosts.active_mut().award_xp(
                attacker_cid,
                1,
                5.0 * destroyed as f32,
                "destroying enemy spawn",
                &mut self.state,
            );
        }
    }
}

fn is_player_alive_for_territory(ps: &PlayerState) -> bool {
    let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
    ps.stats[STAT_HEALTH] > 0
        && ps.pm_type == PmType::Normal as i32
        && !pm_flags.contains(PmFlags::LIMBO)
}

fn is_player_spectator(ps: &PlayerState) -> bool {
    let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
    team_from_player_state(ps) == EntityTeam::Neutral
        || ps.pm_type == PmType::Spectator as i32
        || pm_flags.contains(PmFlags::FOLLOW)
}

const fn territory_team_label(team: EntityTeam) -> &'static str {
    match team {
        EntityTeam::Axis => "Axis",
        EntityTeam::Allies => "Allies",
        EntityTeam::Neutral => "Neutral",
    }
}

fn sanitize_territory_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '"' { '\'' } else { c })
        .take(128)
        .collect()
}
