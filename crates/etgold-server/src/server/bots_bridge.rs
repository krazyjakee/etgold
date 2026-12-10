mod commands;

use std::time::Instant;

use super::CS_INTERMISSION;
use super::engine_bridge::ServerState;
use super::snapshots::team_from_player_state;
use super::territory_bridge::AUTO_SQUAD_INTERVAL_MS;
use crate::bots::{
    BotFillMode, BotMatchPhase, BotPlayerObservation, BotWorldContext, SpawnedBotSlot,
    build_bot_userinfo,
};
use crate::client::{ClientSlotState, ServerClient};
use crate::interest::EntityTeam;

impl super::DedicatedServer {
    /// Whether ETGold's built-in Rust bot runtime owns bot simulation for the active map and
    /// `bot_engine` setting.
    #[inline]
    pub(super) const fn native_bots_enabled(&self) -> bool {
        self.state.native_bots_enabled()
    }

    pub(super) fn count_human_teams(&self) -> (usize, usize) {
        if !self.game_initialized {
            return (0, 0);
        }
        let mut axis = 0usize;
        let mut allies = 0usize;
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            let Some(client) = slot.as_ref() else {
                continue;
            };
            if client.is_bot || !ServerState::is_live_client_state(client.state) {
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
            match team_from_player_state(ps) {
                EntityTeam::Axis => axis += 1,
                EntityTeam::Allies => allies += 1,
                EntityTeam::Neutral => {}
            }
        }
        (axis, allies)
    }

    pub(super) fn spawn_bot_slot(
        &mut self,
        spawned: SpawnedBotSlot,
        now: Instant,
    ) -> Result<(), String> {
        let slot_idx = spawned.client_num;
        if !self.native_bots_enabled() {
            self.bot_runtime.on_bot_removed(slot_idx);
            return Err(format!(
                "native bots are disabled on Classic maps (bot_engine={}); set bot_engine native \
                 or use Omni-Bot instead",
                self.state.bot_engine.as_str()
            ));
        }
        let max_clients = self
            .state
            .effective_max_clients()
            .min(self.state.clients.len());
        if slot_idx >= max_clients {
            self.bot_runtime.on_bot_removed(slot_idx);
            return Err(format!(
                "bot slot {slot_idx} out of range (max_clients={max_clients})"
            ));
        }
        let mut client = ServerClient::new_bot(slot_idx, spawned.userinfo, now);
        client.update_profile_for_mode(self.state.mode);
        client
            .timing_guard
            .reset_for_active(self.state.level_time_ms);
        self.state.set_client_slot(slot_idx, client);
        self.bot_runtime.on_bot_added(slot_idx);

        if self.game_initialized {
            match self.hosts.active_mut().client_connect(
                slot_idx as i32,
                true,
                true,
                &mut self.state,
            ) {
                Ok(None) => {
                    self.seed_initial_territory_sync_for_client(slot_idx);
                    let _ = self
                        .hosts
                        .active_mut()
                        .client_begin(slot_idx as i32, &mut self.state);
                    self.sync_bot_team_and_class(slot_idx, now);
                }
                Ok(Some(reason)) => {
                    self.bot_runtime.on_bot_removed(slot_idx);
                    self.state.remove_client_slot(slot_idx);
                    return Err(reason);
                }
                Err(err) => {
                    self.bot_runtime.on_bot_removed(slot_idx);
                    self.state.remove_client_slot(slot_idx);
                    return Err(err.to_string());
                }
            }
        }
        Ok(())
    }

    pub(super) fn sync_bot_team_and_class(&mut self, slot_idx: usize, now: Instant) {
        if !self.native_bots_enabled() {
            return;
        }
        let Some((team, class)) = self.bot_runtime.manager.agent_mut(slot_idx).map(|agent| {
            agent.team_class_synced = true;
            (agent.team, agent.class)
        }) else {
            return;
        };
        // One `team <t> <class>` command (ET `Cmd_Team_f`): the class rides along with the team
        // join so it applies at that spawn. A separate `class` after the join spawn only latches
        // until the next respawn, leaving every bot on the default class.
        let cmd = format!(
            "team {} {}",
            team.et_team_cmd_arg(),
            class.et_class_cmd_arg()
        );
        self.execute_client_command(slot_idx, &cmd, false, now);
    }

    fn collect_bot_player_observations(&mut self) -> Vec<BotPlayerObservation> {
        let mut out = Vec::with_capacity(self.state.active_client_count());
        let mut score_changed = false;
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            let Some(client) = slot.as_mut() else {
                continue;
            };
            if !ServerState::is_live_client_state(client.state) {
                continue;
            }
            let is_bot = client.is_bot;
            let cid = slot_idx as i32;
            let ps = self.hosts.active().client_player_state(cid);
            if is_bot {
                let score = i32::from(ps.persistant[0]);
                if client.score != score {
                    client.score = score;
                    score_changed = true;
                }
            }
            let seat = self.hosts.active().bot_player_seat(cid);
            let water_level = self.hosts.active().bot_player_water_level(cid);
            out.push(BotPlayerObservation::from_player_state_with_water_level(
                slot_idx,
                is_bot,
                ps,
                seat,
                water_level,
                self.state.world.collision(),
            ));
        }
        if score_changed {
            self.state.invalidate_oob_cache();
        }
        out
    }

    pub(super) fn reconcile_bot_quota(&mut self, now: Instant) {
        if !self.native_bots_enabled() {
            return;
        }
        let enabled = self.bot_runtime.manager.config.enable;
        let fill_mode = self.bot_runtime.fill_mode;
        let configured_min = self.bot_runtime.manager.config.min_players;
        let min_bots_floor = self.bot_runtime.omnibot_min_bots;
        if enabled
            && (fill_mode == BotFillMode::Off || (configured_min == 0 && min_bots_floor == 0))
        {
            return;
        }
        let max_clients = self.state.effective_max_clients();
        let occupied: Vec<bool> = (0..max_clients)
            .map(|i| {
                self.state
                    .clients
                    .get(i)
                    .and_then(Option::as_ref)
                    .is_some_and(|c| c.state != ClientSlotState::Free)
            })
            .collect();
        let (human_axis, human_allies) = self.count_human_teams();
        let total_humans = self.state.human_client_count();

        if enabled && fill_mode == BotFillMode::Fixed {
            self.bot_runtime.manager.config.min_players =
                total_humans.saturating_add(configured_min.max(min_bots_floor));
        } else if enabled && min_bots_floor > 0 {
            self.bot_runtime.manager.config.min_players =
                configured_min.max(total_humans.saturating_add(min_bots_floor));
        }
        let res = self.bot_runtime.manager.reconcile_quota(
            max_clients,
            human_axis,
            human_allies,
            &occupied,
            false,
        );
        self.bot_runtime.manager.config.min_players = configured_min;

        let mut roster_changed = false;
        for slot in res.kicked {
            if self.drop_client_slot(slot, "Bot quota rebalance", now) {
                roster_changed = true;
            }
        }
        for (slot, _) in res.team_changed {
            self.sync_bot_team_and_class(slot, now);
            roster_changed = true;
        }
        if !res.added.is_empty() {
            let mut players = self.collect_bot_player_observations();
            let has_vehicles = !self
                .hosts
                .active()
                .bot_vehicle_snapshots(&|_| false)
                .is_empty();
            for mut spawned in res.added {
                let (balanced_class, _, _) = self.bot_runtime.select_balanced_class_and_loadout(
                    spawned.team,
                    &players,
                    has_vehicles,
                );
                if let Some(agent) = self.bot_runtime.manager.agent_mut(spawned.client_num) {
                    agent.class = balanced_class;
                }
                spawned.class = balanced_class;
                spawned.userinfo = build_bot_userinfo(&spawned.name, spawned.team, balanced_class);
                let slot_idx = spawned.client_num;
                if self.spawn_bot_slot(spawned, now).is_ok() {
                    roster_changed = true;
                    let ps = self.hosts.active().client_player_state(slot_idx as i32);
                    let seat = self.hosts.active().bot_player_seat(slot_idx as i32);
                    players.push(BotPlayerObservation::from_player_state(
                        slot_idx,
                        true,
                        ps,
                        seat,
                        self.state.world.collision(),
                    ));
                }
            }
        }
        if roster_changed {
            self.sync_native_serverinfo_status();
        }
    }

    fn sync_classic_bot_scores(&mut self) {
        if self.state.active_bot_count() == 0 {
            return;
        }
        let mut score_changed = false;
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            let Some(client) = slot.as_mut() else {
                continue;
            };
            if !client.is_bot || !ServerState::is_live_client_state(client.state) {
                continue;
            }
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            let score = i32::from(ps.persistant[0]);
            if client.score != score {
                client.score = score;
                score_changed = true;
            }
        }
        if score_changed {
            self.state.invalidate_oob_cache();
        }
    }

    pub(super) fn tick_bots(&mut self, dt_ms: i32, now: Instant) {
        if !self.game_initialized {
            return;
        }
        if !self.native_bots_enabled() {
            self.sync_classic_bot_scores();
            return;
        }
        let intermission = self.territory_intermission
            || self
                .state
                .world
                .configstrings()
                .get(&CS_INTERMISSION)
                .is_some_and(|v| !v.is_empty() && v != "0");
        let gamestate = self.state.cvars.get_i32("gamestate").unwrap_or(0);
        let phase = if intermission {
            BotMatchPhase::Intermission
        } else if gamestate == 1 || gamestate == 2 || gamestate == 4 {
            BotMatchPhase::Warmup
        } else {
            BotMatchPhase::Active
        };
        self.bot_runtime.manager.set_match_phase(phase);

        let due_quota = self.bot_runtime.quota_dirty
            || self
                .state
                .level_time_ms
                .saturating_sub(self.bot_runtime.last_quota_check_ms)
                >= 1_000;
        if due_quota {
            self.bot_runtime.last_quota_check_ms = self.state.level_time_ms;
            self.bot_runtime.quota_dirty = false;
            self.reconcile_bot_quota(now);
        }

        if self.bot_runtime.classic_observer.is_some() {
            self.bot_runtime
                .sync_classic_configstrings_if_needed(self.state.world.configstrings());
            let (cs_updates, cmd_updates) = self
                .state
                .bot_observer_inbox
                .drain_for_server(self.state.server_id);
            for (index, value, ts) in cs_updates {
                self.bot_runtime
                    .ingest_classic_configstring(index, &value, ts);
            }
            for (cmd, ts) in cmd_updates {
                self.bot_runtime.ingest_classic_server_command(&cmd, ts);
            }
        }

        if self.bot_runtime.manager.bot_count() == 0 {
            return;
        }

        let players = self.collect_bot_player_observations();
        let vehicles = {
            let clients = &self.state.clients;
            self.hosts.active().bot_vehicle_snapshots(&|cid| {
                usize::try_from(cid)
                    .ok()
                    .and_then(|s| clients.get(s))
                    .and_then(Option::as_ref)
                    .is_some_and(|c| !c.is_bot && ServerState::is_live_client_state(c.state))
            })
        };
        let smoke_clouds = self.hosts.active().bot_smoke_clouds();
        let hazards = self.hosts.active().bot_world_hazards();
        let pickups = self.hosts.active().bot_world_pickups();
        let armed_dynamite = self.hosts.active().bot_armed_dynamite();
        let map_objectives = self.hosts.active().bot_map_objectives();
        let dynamic_bridges = self.hosts.active().bot_dynamic_bridges();
        if let Some(nav) = self.state.world.navmesh() {
            self.bot_runtime.sync_dynamic_bridges(nav, &dynamic_bridges);
        }
        if self.bot_runtime.classic_observer.is_some() {
            let shared_entities = self.hosts.active().bot_observed_shared_entities();
            self.bot_runtime.observe_classic_world(
                self.state.level_time_ms,
                &shared_entities,
                &players,
                &armed_dynamite,
                self.state.world.navmesh(),
            );
        }
        let mg42_emplacements = self.hosts.active().bot_mg42_emplacements();
        let team_landmines = (
            self.hosts
                .active()
                .bot_team_active_landmines(EntityTeam::Axis),
            self.hosts
                .active()
                .bot_team_active_landmines(EntityTeam::Allies),
        );
        let friendly_fire = self.state.cvars.get_i32("g_friendlyFire").unwrap_or(1) != 0;
        let sv_fps = self.state.config.sv_fps.max(1);
        let human_count = self.state.human_client_count();

        let batch = {
            let ctx = BotWorldContext {
                tick: self.frame_count,
                level_time_ms: self.state.level_time_ms,
                dt_ms: dt_ms.max(1) as u32,
                sv_fps,
                human_count,
                friendly_fire,
                world: self.state.world.collision(),
                navmesh: self.state.world.navmesh(),
                players: &players,
                vehicles: &vehicles,
                smoke_clouds: &smoke_clouds,
                hazards: &hazards,
                pickups: &pickups,
                armed_dynamite: &armed_dynamite,
                team_landmines,
                map_objectives: &map_objectives,
                mg42_emplacements: &mg42_emplacements,
            };
            let use_standalone_ft =
                self.native_fireteams_enabled() && self.territory_engine.is_none();
            let standalone_ft = use_standalone_ft.then_some(&mut self.standalone_fireteams);
            self.bot_runtime
                .step_tick(&ctx, self.territory_engine.as_mut(), standalone_ft)
        };

        if batch.fireteams_changed {
            self.publish_fireteam_configstrings();
        }
        if self
            .state
            .level_time_ms
            .saturating_sub(self.last_auto_squad_ms)
            >= AUTO_SQUAD_INTERVAL_MS
            || self.last_auto_squad_ms == 0
        {
            self.last_auto_squad_ms = self.state.level_time_ms;
            self.auto_populate_human_fireteams();
        }

        for action in batch.actions {
            let slot_idx = action.slot_idx;
            let is_live_bot = self
                .state
                .clients
                .get(slot_idx)
                .and_then(Option::as_ref)
                .is_some_and(|c| c.is_bot && ServerState::is_live_client_state(c.state));
            if !is_live_bot {
                continue;
            }
            for cmd_str in &action.client_commands {
                self.execute_client_command(slot_idx, cmd_str, false, now);
            }
            let still_live_bot = self
                .state
                .clients
                .get_mut(slot_idx)
                .and_then(Option::as_mut)
                .is_some_and(|client| {
                    if !client.is_bot || !ServerState::is_live_client_state(client.state) {
                        return false;
                    }
                    client.last_usercmd = action.cmd;
                    client.last_raw_usercmd_time = action.cmd.server_time;
                    true
                });
            if !still_live_bot {
                continue;
            }
            if self.territory_engine.is_some() {
                self.territory_last_input
                    .insert(slot_idx, (action.cmd.server_time, action.cmd.angles));
            }
            let _ = self
                .hosts
                .active_mut()
                .client_think(slot_idx as i32, &mut self.state);
        }
    }
}
