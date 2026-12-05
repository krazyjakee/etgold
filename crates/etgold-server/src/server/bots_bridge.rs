use std::fmt::Write as _;
use std::time::Instant;

use etgold_net::EtGoldServerMode;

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
    /// Whether ETGold's built-in Rust bot runtime is active for the current server mode.
    ///
    /// Classic maps (`EtGoldServerMode::Classic`) rely on `qagame`'s existing Omni-Bot
    /// integration instead of ETGold's native bot logic.
    #[inline]
    pub(super) const fn native_bots_enabled(&self) -> bool {
        matches!(self.state.mode, EtGoldServerMode::Native)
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
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            match team_from_player_state(&ps) {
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
            return Err(
                "native bots are disabled on Classic maps; use Omni-Bot instead".to_owned(),
            );
        }
        if slot_idx >= self.state.clients.len() {
            self.bot_runtime.on_bot_removed(slot_idx);
            return Err(format!("bot slot {slot_idx} out of range"));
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
            out.push(BotPlayerObservation::from_player_state(
                slot_idx,
                is_bot,
                ps,
                seat,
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
        if enabled && (fill_mode == BotFillMode::Off || configured_min == 0) {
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
                total_humans.saturating_add(configured_min);
        }
        let res = self.bot_runtime.manager.reconcile_quota(
            max_clients,
            human_axis,
            human_allies,
            &occupied,
            false,
        );
        self.bot_runtime.manager.config.min_players = configured_min;

        for slot in res.kicked {
            let _ = self.drop_client_slot(slot, "Bot quota rebalance", now);
        }
        for (slot, _) in res.team_changed {
            self.sync_bot_team_and_class(slot, now);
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
            let standalone_ft = self
                .territory_engine
                .is_none()
                .then_some(&mut self.standalone_fireteams);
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

    pub(super) fn format_bot_status(&self) -> String {
        if !self.native_bots_enabled() {
            let omnibot_enable = self.state.cvars.get_i32("omnibot_enable").unwrap_or(0);
            return format!(
                "bots: native_ai=disabled (Classic map uses Omni-Bot) bots={} humans={} \
                 omnibot_enable={omnibot_enable}\n",
                self.state.active_bot_count(),
                self.state.human_client_count(),
            );
        }
        let cfg = &self.bot_runtime.manager.config;
        let (bot_ax, bot_al) = self.bot_runtime.manager.team_counts();
        let nav_str = self.state.world.navmesh().map_or_else(
            || "none".to_owned(),
            |nav| format!("{} polys", nav.total_polys()),
        );
        let mode_str = if self.territory_engine.is_some() {
            "territory".to_owned()
        } else if let Some(goals) = self.bot_runtime.classic_goals.as_ref() {
            format!(
                "classic({:?}, {} goals)",
                self.bot_runtime.classic_mode,
                goals.goals.len()
            )
        } else {
            "none".to_owned()
        };
        let mut out = format!(
            "bots: total={} (axis={} allies={}) humans={} enable={} fill={} min={} max={} \
             skill={} sleep_when_empty={} nav={} ai_mode={}\n{}\n",
            self.bot_runtime.manager.bot_count(),
            bot_ax,
            bot_al,
            self.state.human_client_count(),
            u8::from(cfg.enable),
            self.bot_runtime.fill_mode.as_str(),
            cfg.min_players,
            cfg.max_bots,
            cfg.difficulty.as_i32(),
            u8::from(self.bot_runtime.scheduler.config.sleep_when_empty),
            nav_str,
            mode_str,
            self.bot_runtime.scheduler.telemetry().summary_line(),
        );
        for agent in self.bot_runtime.manager.agents() {
            let team_label = format!("{:?}", agent.team);
            let class_label = format!("{:?}", agent.class);
            let cid = agent.client_num as i32;
            let ps = self.hosts.active().client_player_state(cid);
            let pos = ps.origin;
            let seat = self
                .hosts
                .active()
                .bot_player_seat(cid)
                .map_or_else(String::new, |s| {
                    format!(
                        " seat={}:{}{}",
                        s.vehicle_entity_num,
                        s.seat_index,
                        self.bot_runtime.debug_vehicle_label(agent.client_num)
                    )
                });
            let path = agent.locomotion.path().map_or_else(
                || "none".to_owned(),
                |p| {
                    let wp = agent
                        .locomotion
                        .current_waypoint()
                        .map_or(-1.0, |w| w.pos.distance(pos));
                    format!(
                        "{}wp{} next={wp:.0}",
                        if p.partial { "partial:" } else { "" },
                        p.waypoints.len()
                    )
                },
            );
            let goal = agent.goal.map_or(-1.0, |g| g.distance(pos));
            let _ = writeln!(
                out,
                "  slot={:<3} {:<18} team={:<6} class={:<9} vital={:?} hp={} score={} \
                 pos=({:.0},{:.0},{:.0}){seat} job={} goal_dist={goal:.0} path={path}",
                agent.client_num,
                agent.name,
                team_label,
                class_label,
                agent.vital,
                ps.stats[0],
                ps.persistant[0],
                pos.x,
                pos.y,
                pos.z,
                self.bot_runtime.debug_job_label(agent.client_num),
            );
        }
        out
    }
}
