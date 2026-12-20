mod admin_cmds;
mod authoring;
mod commands;
#[cfg(test)]
mod commands_tests;
mod compat_sync;
mod diag_cmds;
mod status;

use std::time::Instant;

use super::CS_INTERMISSION;
use super::engine_bridge::ServerState;
use super::snapshots::team_from_player_state;
use super::territory_bridge::AUTO_SQUAD_INTERVAL_MS;
use crate::bots::{
    BotDebugAuthContext, BotDebugBotInput, BotDebugCamera, BotDebugWorldView, BotFillMode,
    BotMatchPhase, BotPlayerObservation, BotWorldContext, SpawnedBotSlot, build_bot_userinfo,
};
use crate::client::{ClientSlotState, ServerClient};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;

/// Reusable per-tick snapshot buffers hoisted onto [`super::DedicatedServer`] so `tick_bots`
/// avoids reallocating a dozen world-view `Vec`s every server tick.
#[derive(Debug, Default)]
pub(in crate::server) struct BotBridgeScratch {
    pub(in crate::server) players: Vec<BotPlayerObservation>,
    pub(in crate::server) vehicles: Vec<crate::bots::BotVehicleSnapshot>,
    pub(in crate::server) smoke_clouds: Vec<crate::bots::SmokeCloud>,
    pub(in crate::server) hazards: Vec<crate::bots::WorldHazard>,
    pub(in crate::server) pickups: Vec<crate::bots::WorldPickup>,
    pub(in crate::server) dynamite: crate::bots::BotDynamite,
    pub(in crate::server) map_objectives: Vec<crate::objectives::BotMapObjective>,
    pub(in crate::server) capture_flags: Vec<crate::objectives::BotCaptureFlag>,
    pub(in crate::server) carryable_tasks: Vec<crate::objectives::BotCarryableTask>,
    pub(in crate::server) dynamic_bridges: Vec<crate::objectives::BotDynamicBridge>,
    pub(in crate::server) mg42_emplacements: Vec<crate::bots::mg42::BotMg42Emplacement>,
    pub(in crate::server) shared_entities: Vec<crate::bots::classic_modes::ObservedSharedEntity>,
}

impl BotBridgeScratch {
    pub(in crate::server) fn with_player_capacity(max_slots: usize) -> Self {
        Self {
            players: Vec::with_capacity(max_slots),
            ..Self::default()
        }
    }
}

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

    fn classic_reinforce_remaining_ms(&self, team: EntityTeam) -> Option<u32> {
        let cs = &self.bot_runtime.classic_observer.as_ref()?.configstrings;
        let (name, offset) = match team {
            EntityTeam::Axis => ("g_redlimbotime", cs.axis_reinforce_offset_ms),
            EntityTeam::Allies => ("g_bluelimbotime", cs.allies_reinforce_offset_ms),
            EntityTeam::Neutral => return None,
        };
        let cycle = i64::from(self.state.cvars.get_i32(name).filter(|&ms| ms > 0)?);
        let start = self
            .state
            .world
            .configstrings()
            .get(&super::CS_LEVEL_START_TIME)?
            .trim()
            .parse::<i32>()
            .ok()?;
        let elapsed =
            i64::from(self.state.level_time_ms) - i64::from(start) + i64::from(offset.unwrap_or(0));
        Some((cycle - elapsed.rem_euclid(cycle)) as u32)
    }

    fn collect_bot_player_observations_into(&mut self, out: &mut Vec<BotPlayerObservation>) {
        out.clear();
        let active = self.state.active_client_count();
        if out.capacity() < active {
            out.reserve(active - out.len());
        }
        let mut score_changed = false;
        let host = self.hosts.active();
        let world = self.state.world.collision();
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            let Some(client) = slot.as_mut() else {
                continue;
            };
            if !ServerState::is_live_client_state(client.state) {
                continue;
            }
            let is_bot = client.is_bot;
            let cid = slot_idx as i32;
            let owned;
            let ps = if let Some(ps) = host.client_player_state_ref(cid) {
                ps
            } else {
                owned = host.client_player_state(cid);
                &owned
            };
            if is_bot {
                let score = i32::from(ps.persistant[0]);
                if client.score != score {
                    client.score = score;
                    score_changed = true;
                }
            }
            let seat = host.bot_player_seat(cid);
            let water_level = host.bot_player_water_level(cid);
            let mut obs = BotPlayerObservation::from_player_state_ref_with_water_level(
                slot_idx,
                is_bot,
                ps,
                seat,
                water_level,
                world,
            );
            if is_bot && obs.alive {
                obs.scenario_goal = host.bot_scenario_goal(cid);
            }
            out.push(obs);
        }
        if score_changed {
            self.state.invalidate_oob_cache();
        }
    }

    fn collect_bot_player_observations(&mut self) -> Vec<BotPlayerObservation> {
        let mut out = Vec::with_capacity(self.state.active_client_count());
        self.collect_bot_player_observations_into(&mut out);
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
        let res = if !self.bot_runtime.balance_teams {
            let preview =
                self.bot_runtime
                    .manager
                    .plan_quota(max_clients, human_axis, human_allies, false);
            if preview.add_axis == 0
                && preview.add_allies == 0
                && preview.kick_axis == 0
                && preview.kick_allies == 0
            {
                Default::default()
            } else {
                self.bot_runtime.manager.reconcile_quota(
                    max_clients,
                    human_axis,
                    human_allies,
                    &occupied,
                    false,
                )
            }
        } else {
            self.bot_runtime.manager.reconcile_quota(
                max_clients,
                human_axis,
                human_allies,
                &occupied,
                false,
            )
        };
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
                    let cid = slot_idx as i32;
                    let host = self.hosts.active();
                    let owned;
                    let ps = if let Some(ps) = host.client_player_state_ref(cid) {
                        ps
                    } else {
                        owned = host.client_player_state(cid);
                        &owned
                    };
                    let seat = host.bot_player_seat(cid);
                    players.push(BotPlayerObservation::from_player_state_ref(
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
            let cid = slot_idx as i32;
            let owned;
            let ps = if let Some(ps) = self.hosts.active().client_player_state_ref(cid) {
                ps
            } else {
                owned = self.hosts.active().client_player_state(cid);
                &owned
            };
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

        self.bot_runtime
            .initialize_map_ai(self.state.level_time_ms, self.state.world.navmesh());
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

        if self.bot_runtime.manager.bot_count() == 0 || self.bot_runtime.bots_paused {
            return;
        }

        let mut scratch = std::mem::take(&mut self.bot_bridge_scratch);
        self.collect_bot_player_observations_into(&mut scratch.players);
        for obs in scratch.players.iter_mut().filter(|p| p.is_bot && p.wounded) {
            obs.reinforce_remaining_ms = self
                .hosts
                .active()
                .bot_reinforce_remaining_ms(obs.slot_idx as i32, self.state.level_time_ms)
                .or_else(|| self.classic_reinforce_remaining_ms(obs.team.to_entity_team()));
        }
        {
            let clients = &self.state.clients;
            self.hosts.active().bot_vehicle_snapshots_into(
                &|cid| {
                    usize::try_from(cid)
                        .ok()
                        .and_then(|s| clients.get(s))
                        .and_then(Option::as_ref)
                        .is_some_and(|c| !c.is_bot && ServerState::is_live_client_state(c.state))
                },
                &mut scratch.vehicles,
            );
        }
        self.hosts
            .active()
            .bot_smoke_clouds_into(&mut scratch.smoke_clouds);
        self.hosts
            .active()
            .bot_world_hazards_into(&mut scratch.hazards);
        self.hosts
            .active()
            .bot_world_pickups_into(&mut scratch.pickups);
        self.hosts.active().bot_dynamite_into(&mut scratch.dynamite);
        self.hosts
            .active()
            .bot_map_objectives_into(&mut scratch.map_objectives);
        self.hosts
            .active()
            .bot_capture_flags_into(&mut scratch.capture_flags);
        self.hosts
            .active()
            .bot_carryable_tasks_into(&mut scratch.carryable_tasks);
        self.hosts
            .active()
            .bot_dynamic_bridges_into(&mut scratch.dynamic_bridges);
        if let Some(nav) = self.state.world.navmesh() {
            self.bot_runtime
                .sync_dynamic_bridges(nav, &scratch.dynamic_bridges);
        }
        if self.bot_runtime.classic_observer.is_some() {
            self.hosts
                .active()
                .bot_observed_shared_entities_into(&mut scratch.shared_entities);
            self.bot_runtime.observe_classic_world(
                self.state.level_time_ms,
                &scratch.shared_entities,
                &scratch.players,
                &scratch.dynamite.armed,
                self.state.world.navmesh(),
            );
        }
        if self.state.mode == etgold_net::EtGoldServerMode::Native {
            self.bot_runtime
                .sync_native_objectives(&scratch.map_objectives, &scratch.capture_flags);
        }
        self.hosts
            .active()
            .bot_mg42_emplacements_into(&mut scratch.mg42_emplacements);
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
                players: &scratch.players,
                vehicles: &scratch.vehicles,
                smoke_clouds: &scratch.smoke_clouds,
                hazards: &scratch.hazards,
                pickups: &scratch.pickups,
                armed_dynamite: &scratch.dynamite.armed,
                unarmed_dynamite: &scratch.dynamite.unarmed,
                team_landmines,
                map_objectives: &scratch.map_objectives,
                capture_flags: &scratch.capture_flags,
                carryable_tasks: &scratch.carryable_tasks,
                mg42_emplacements: &scratch.mg42_emplacements,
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

        if self.bot_debug.has_active_subscribers() {
            self.publish_bot_debug_snapshots(&scratch.players);
        }
        self.bot_bridge_scratch = scratch;
    }

    pub(in crate::server) fn bot_debug_auth_for_slot(
        &self,
        slot_idx: usize,
    ) -> BotDebugAuthContext {
        let sv_cheats = self.state.cvars.get_i32("sv_cheats").unwrap_or(0) != 0;
        let Some(client) = self.state.clients.get(slot_idx).and_then(Option::as_ref) else {
            return BotDebugAuthContext::default();
        };
        BotDebugAuthContext {
            is_etgold_client: client.etgold_info.is_some(),
            is_bot: client.is_bot,
            sv_cheats,
            is_admin_or_dev: client.addr.ip().is_loopback(),
        }
    }

    pub(in crate::server) fn bot_debug_camera_for_slot(&self, slot_idx: usize) -> BotDebugCamera {
        let cid = slot_idx as i32;
        let owned;
        let ps = if let Some(ps) = self.hosts.active().client_player_state_ref(cid) {
            ps
        } else {
            owned = self.hosts.active().client_player_state(cid);
            &owned
        };
        let pitch = ps.viewangles.x.to_radians();
        let yaw = ps.viewangles.y.to_radians();
        let (sp, cp) = pitch.sin_cos();
        let (sy, cy) = yaw.sin_cos();
        BotDebugCamera {
            origin: ps.origin + glam::Vec3::new(0.0, 0.0, ps.viewheight as f32),
            forward: glam::Vec3::new(cp * cy, cp * sy, -sp),
        }
    }

    fn publish_bot_debug_snapshots(&mut self, players: &[BotPlayerObservation]) {
        let sv_cheats = self.state.cvars.get_i32("sv_cheats").unwrap_or(0) != 0;
        let clients = &self.state.clients;
        self.bot_debug.prune_unauthorized(|slot| {
            let Some(c) = clients.get(slot).and_then(Option::as_ref) else {
                return false;
            };
            ServerState::is_live_client_state(c.state)
                && BotDebugAuthContext {
                    is_etgold_client: c.etgold_info.is_some(),
                    is_bot: c.is_bot,
                    sv_cheats,
                    is_admin_or_dev: c.addr.ip().is_loopback(),
                }
                .authorize()
                .is_ok()
        });
        if !self.bot_debug.has_active_subscribers() {
            return;
        }
        let bot_inputs: Vec<BotDebugBotInput> = players
            .iter()
            .filter(|p| p.is_bot)
            .map(|p| BotDebugBotInput {
                slot: p.slot_idx,
                origin: p.origin,
                health: p.health,
                stalled_ms: None,
                perceived_targets: self.bot_runtime.perception_target_count(p.slot_idx),
                los_rays: Vec::new(),
            })
            .collect();
        let view = BotDebugWorldView {
            server_time_ms: self.state.level_time_ms,
            navmesh: self.state.world.navmesh(),
            dynamic_nav: &self.bot_runtime.manager.dynamic_nav,
            classic_goals: self.bot_runtime.classic_goals.as_ref(),
            blackboard: &self.bot_runtime.blackboard,
            runtime: &self.bot_runtime,
            bot_inputs: &bot_inputs,
            extra_route_edges: &[],
        };
        let hosts = &self.hosts;
        let deliveries = self.bot_debug.publish_due_snapshots(&view, |slot| {
            let ps = hosts.active().client_player_state(slot as i32);
            let pitch = ps.viewangles.x.to_radians();
            let yaw = ps.viewangles.y.to_radians();
            let (sp, cp) = pitch.sin_cos();
            let (sy, cy) = yaw.sin_cos();
            Some(BotDebugCamera {
                origin: ps.origin + glam::Vec3::new(0.0, 0.0, ps.viewheight as f32),
                forward: glam::Vec3::new(cp * cy, cp * sy, -sp),
            })
        });
        for (slot, cmds) in deliveries {
            for cmd in cmds {
                self.state.send_server_command(slot as i32, &cmd);
            }
        }
    }
}
