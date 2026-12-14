//! Map-change, round-restart, script-reload, navmesh-rebake, Classic observer ingestion, and
//! bot-slot lifecycle transitions for [`BotRuntime`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use etgold_bsp::EgwNavMesh;
use etgold_nav::{NavBakeConfig, bake_bsp_navmesh_bytes, bsp_cache_crc};
use etgold_vfs::Vfs;

use super::observation::BotPlayerObservation;
use super::script_probe::{
    load_bot_hints_with_home, load_goals_gm_with_home, probe_first_existing_map_file,
    probe_map_scripts, stock_hints, write_encoded_navmesh_atomic,
};
use super::vfs_load::navcache_path_for_map;
use super::{BotBrainState, BotRuntime, BotScriptSummary};
use crate::bots::classic_modes::{
    ArmedDynamite, BotTriggerEvent, ClassicGameMode, ClassicWorldObserver, ObservedSharedEntity,
    apply_goals_gm, discover_classic_goals,
};
use crate::bots::objectives::EgwObjectiveMap;
use crate::bots::path::BotTeam;

impl BotRuntime {
    /// Reset transient per-map AI state, discover classic W:ET goals (+ optional `.bot.toml`
    /// hints and `_goals.gm` tables) when not running Territory mode, and preserve active bot
    /// slots across map changes.
    pub fn on_map_change(
        &mut self,
        map_name: &str,
        entity_string: &str,
        gametype: i32,
        has_territory_engine: bool,
        vfs: &Vfs,
    ) {
        self.on_map_change_with_world(
            map_name,
            entity_string,
            gametype,
            has_territory_engine,
            vfs,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_map_change_with_world(
        &mut self,
        map_name: &str,
        entity_string: &str,
        gametype: i32,
        has_territory_engine: bool,
        vfs: &Vfs,
        world: Option<&dyn etgold_physics::CollisionWorld>,
    ) {
        self.manager.on_map_change();
        self.scheduler.on_map_change();
        self.blackboard.clear();
        self.sector_cache.clear();
        self.spatial_grid.clear();
        self.voice_throttle.clear();
        self.sensory_events.clear();
        self.pending_human_requests.clear();
        self.mg42.clear();
        self.class_manager.clear_stage_limits();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        self.vehicle_dismount_until_ms.clear();
        for brain in self.brains.values_mut() {
            *brain = BotBrainState::default();
        }
        self.active_script_summary = BotScriptSummary::default();
        self.classic_observer = None;
        self.reload_bot_scripts_with_world(
            map_name,
            entity_string,
            gametype,
            has_territory_engine,
            vfs,
            None,
            world,
        );
        self.quota_dirty = true;
    }

    /// Hot-reload `.bot.toml` hints and Omni-Bot `<map>_goals.gm` tables from `home_game_dir` /
    /// `vfs`, re-evaluating [`crate::bots::ClassicMapGoals`] and [`EgwObjectiveMap`] without
    /// restarting the match or disconnecting any bots.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reload_bot_scripts_with_world(
        &mut self,
        map_name: &str,
        entity_string: &str,
        gametype: i32,
        has_territory_engine: bool,
        vfs: &Vfs,
        home_game_dir: Option<&Path>,
        world: Option<&dyn etgold_physics::CollisionWorld>,
    ) -> BotScriptSummary {
        self.classic_mode = ClassicGameMode::from_et_gametype(gametype);
        self.reset_map_ai();
        self.clear_bot_goal_decisions(None);
        self.blackboard.clear();
        self.class_manager.clear_stage_limits();

        if has_territory_engine {
            self.classic_goals = None;
            self.classic_observer = None;
            self.egw_objective_map = None;
            self.active_script_summary =
                probe_map_scripts(map_name, vfs, home_game_dir, None, None, None, None);
            return self.active_script_summary.clone();
        }

        let mut parsed_entities = etgold_bsp::parse_entities(entity_string).unwrap_or_default();
        if let Some(world) = world {
            for entity in &mut parsed_entities {
                crate::objectives::locate_trigger(&mut entity.properties, world);
            }
        }
        self.classic_observer
            .get_or_insert_with(|| ClassicWorldObserver::from_bsp_entities(&parsed_entities));
        let mut goals = discover_classic_goals(&parsed_entities);
        let loaded_gm = load_goals_gm_with_home(vfs, home_game_dir, map_name);
        let loaded_hints = load_bot_hints_with_home(vfs, home_game_dir, map_name).or_else(|| {
            if loaded_gm.is_some() || goals.goals.is_empty() {
                return None;
            }
            stock_hints(map_name)
        });
        if let Some((_, ref hints)) = loaded_hints {
            goals.apply_hints(hints);
        }
        let gm_report = loaded_gm
            .as_ref()
            .map(|(_, parsed)| apply_goals_gm(&mut goals, parsed));
        goals.configure_blackboard_caps(&mut self.blackboard);
        self.classic_goals = Some(goals);

        let mut obj_map = EgwObjectiveMap::from_entity_string(entity_string);
        if let Some((_, ref hints)) = loaded_hints {
            obj_map.apply_hints(hints);
        }
        // Native flags and carryables have their own live task lists. Keep BSP
        // team_WOLF_checkpoint maps on the Classic goal and script path.
        let has_native_tasks = parsed_entities.iter().any(|entity| {
            entity.classname().map(str::trim).is_some_and(|name| {
                name.eq_ignore_ascii_case("egw_capture_flag")
                    || name.eq_ignore_ascii_case("egw_carryable")
                    || name.eq_ignore_ascii_case("egw_dropoff_zone")
            })
        });
        self.egw_objective_map = (obj_map.has_objectives() || has_native_tasks).then_some(obj_map);

        let prev_navlinks = self
            .active_script_summary
            .navlinks_override_path
            .clone()
            .map(|p| (p, self.active_script_summary.navlinks_override_count));
        self.active_script_summary = probe_map_scripts(
            map_name,
            vfs,
            home_game_dir,
            loaded_hints.as_ref(),
            loaded_gm.as_ref(),
            gm_report,
            prev_navlinks,
        );
        self.load_map_ai(map_name, vfs, home_game_dir, loaded_hints.map(|(_, h)| h));
        self.active_script_summary.clone()
    }

    /// Refresh [`Self::active_script_summary`] discovery metadata if the active map changed
    /// without invoking a full script reload.
    pub fn refresh_script_summary_metadata(
        &mut self,
        map_name: &str,
        vfs: &Vfs,
        home_game_dir: Option<&Path>,
    ) {
        if !self
            .active_script_summary
            .map_name
            .eq_ignore_ascii_case(map_name)
        {
            self.active_script_summary.map_name = map_name.to_owned();
        }
        if self.active_script_summary.bot_toml_path.is_none() {
            self.active_script_summary.bot_toml_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[format!("maps/{map_name}.bot.toml")],
            );
        }
        if self.active_script_summary.goals_gm_path.is_none() {
            self.active_script_summary.goals_gm_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[
                    format!("maps/{map_name}_goals.gm"),
                    format!("nav/{map_name}_goals.gm"),
                    format!("omni-bot/et/nav/{map_name}_goals.gm"),
                ],
            );
        }
        if self.active_script_summary.map_script_path.is_none() {
            self.active_script_summary.map_script_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[format!("maps/{map_name}.script")],
            );
        }
        if self.active_script_summary.map_gm_path.is_none() {
            self.active_script_summary.map_gm_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[
                    format!("maps/{map_name}.gm"),
                    format!("nav/{map_name}.gm"),
                    format!("omni-bot/et/nav/{map_name}.gm"),
                ],
            );
        }
        if self.active_script_summary.navlinks_override_path.is_none() {
            self.active_script_summary.navlinks_override_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[format!("maps/{map_name}.navlinks.toml")],
            );
        }
    }

    /// Invalidate cached navmesh spatial/path structures and clear active bot paths after live
    /// navmesh re-baking or off-mesh link edits.
    pub fn invalidate_nav_caches(&mut self) {
        self.scheduler.clear_paths();
        self.sector_cache.clear();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        let slots: Vec<usize> = self.manager.agents().map(|a| a.client_num).collect();
        for slot in slots {
            if let Some(agent) = self.manager.agent_mut(slot) {
                agent.locomotion.clear_path();
            }
        }
    }

    /// Clear cached per-bot goal decisions and blackboard reservations (for a single `goal_id`,
    /// or all goals when `goal_id` is `None`).
    pub fn clear_bot_goal_decisions(&mut self, goal_id: Option<u64>) {
        for (&slot, brain) in &mut self.brains {
            let match_decision = match goal_id {
                Some(target) => brain.classic_decision.is_some_and(|d| d.goal_id == target),
                None => true,
            };
            if match_decision {
                brain.classic_decision = None;
            }
            let match_reserved = match goal_id {
                Some(target) => brain.reserved_goal_id == Some(target),
                None => brain.reserved_goal_id.is_some(),
            };
            if match_reserved && let Some(gid) = brain.reserved_goal_id.take() {
                if let Some(agent) = self.manager.agent(slot) {
                    self.blackboard.release(agent.team, slot, gid);
                } else {
                    self.blackboard.release_all_for_bot(slot);
                }
            }
        }
    }

    /// Re-bake the active IBSP v47 `.bsp` map from `vfs` using [`etgold_nav::bake_bsp_navmesh`],
    /// atomically refreshing `<fs_homepath>/navcache/<map>_<crc>.egwnav` and invalidating bot
    /// path caches.
    pub fn rebake_navmesh_from_vfs(
        &mut self,
        vfs: &Vfs,
        fs_homepath: &Path,
        map_name: &str,
    ) -> Result<(EgwNavMesh, Option<PathBuf>), String> {
        let trimmed = map_name.trim();
        if trimmed.is_empty() {
            return Err("no active map loaded".to_owned());
        }
        let bsp_path = format!("maps/{trimmed}.bsp");
        let bsp_bytes = vfs
            .read_bytes(&bsp_path)
            .or_else(|_| vfs.read_discoverable_bytes(&bsp_path))
            .map_err(|_| format!("'{bsp_path}' not found in VFS"))?;
        if bsp_bytes.is_empty() {
            return Err(format!("'{bsp_path}' is empty"));
        }
        let config = NavBakeConfig::for_server_bsp_autobake();
        let nav = bake_bsp_navmesh_bytes(&bsp_bytes, &config)
            .map_err(|err| format!("navmesh bake failed: {err}"))?;

        let crc = bsp_cache_crc(&bsp_bytes);
        let cache_path = navcache_path_for_map(fs_homepath, trimmed, crc);
        if let Some(ref path) = cache_path
            && let Err(err) = write_encoded_navmesh_atomic(path, &nav)
        {
            tracing::warn!(path = %path.display(), %err, "failed to update navcache after rebake");
        }
        self.invalidate_nav_caches();
        Ok((nav, cache_path))
    }

    /// Clear all native bot runtime state when entering a Classic map so ETGold's native bot
    /// logic stays completely inactive and `qagame`'s Omni-Bot handles Classic bots.
    pub fn reset_for_classic_map(&mut self) {
        self.reset_map_ai();
        self.manager.clear_bots();
        self.scheduler.on_map_change();
        self.blackboard.clear();
        self.sector_cache.clear();
        self.spatial_grid.clear();
        self.voice_throttle.clear();
        self.sensory_events.clear();
        self.pending_human_requests.clear();
        self.mg42.clear();
        self.class_manager.clear_stage_limits();
        self.debug_bot_flags.clear();
        self.active_script_summary = BotScriptSummary::default();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        self.vehicle_dismount_until_ms.clear();
        self.brains.clear();
        self.egw_objective_map = None;
        self.classic_goals = None;
        self.classic_observer = None;
        self.quota_dirty = false;
    }

    /// Reset transient round state on `map_restart` while keeping map goals & bot roster intact.
    pub fn on_map_restart(&mut self) {
        self.restart_map_ai();
        self.manager.on_map_change();
        self.scheduler.on_map_change();
        self.blackboard.clear();
        self.sector_cache.clear();
        self.voice_throttle.clear();
        self.sensory_events.clear();
        self.pending_human_requests.clear();
        self.mg42.clear();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        self.vehicle_dismount_until_ms.clear();
        for brain in self.brains.values_mut() {
            *brain = BotBrainState::default();
        }
        if let Some(obs) = self.classic_observer.as_mut() {
            obs.reset_for_restart();
        }
        if let Some(goals) = self.classic_goals.as_ref() {
            goals.configure_blackboard_caps(&mut self.blackboard);
        }
    }

    /// Seed the Classic World Observer from the server's full configstring table once after a map
    /// load or `map_restart`.
    pub fn sync_classic_configstrings_if_needed(&mut self, table: &BTreeMap<u16, String>) {
        if let Some(obs) = self.classic_observer.as_mut()
            && obs.needs_initial_configstring_sync()
        {
            obs.sync_all_configstrings(table);
        }
    }

    /// Ingest a runtime `G_SET_CONFIGSTRING` update into the Classic World Observer.
    pub fn ingest_classic_configstring(&mut self, index: u16, value: &str, level_time_ms: i32) {
        if let Some(obs) = self.classic_observer.as_mut() {
            obs.ingest_configstring(index, value, level_time_ms);
        }
    }

    /// Ingest a `G_SEND_SERVER_COMMAND` string into the Classic World Observer trigger bus.
    pub fn ingest_classic_server_command(&mut self, raw_cmd: &str, level_time_ms: i32) {
        if let Some(obs) = self.classic_observer.as_mut() {
            obs.ingest_server_command(raw_cmd, level_time_ms);
        }
    }

    /// Run one frame of the mod-agnostic Classic World Observer (#217): correlate inline `*N`
    /// brush models, toggle [`crate::bots::DynamicNavState`] gates, drain typed trigger events,
    /// and synchronize live gameplay state into [`crate::bots::ClassicMapGoals`].
    pub fn observe_classic_world(
        &mut self,
        level_time_ms: i32,
        shared_entities: &[ObservedSharedEntity],
        players: &[BotPlayerObservation],
        armed_dynamite: &[ArmedDynamite],
        navmesh: Option<&EgwNavMesh>,
    ) {
        let Some(observer) = self.classic_observer.as_mut() else {
            return;
        };
        let events = observer.observe_frame(
            level_time_ms,
            shared_entities,
            players,
            armed_dynamite,
            navmesh,
            &mut self.manager.dynamic_nav,
            self.classic_goals.as_mut(),
        );
        self.advance_map_ai(level_time_ms.max(0) as u64, &events, players, navmesh);
        for ev in events {
            if let BotTriggerEvent::HumanChatRequest {
                sender_slot: Some(slot),
                is_voice,
                text,
                level_time_ms: ev_time,
                ..
            } = ev
                && let Some(p) = players.iter().find(|p| p.slot_idx == slot && !p.is_bot)
                && matches!(p.team, BotTeam::Axis | BotTeam::Allies)
            {
                self.on_human_team_message(is_voice, slot, p.team, p.origin, &text, ev_time, None);
            }
        }
    }

    /// Ensure per-bot brain state exists for newly registered `slot_idx`.
    pub fn on_bot_added(&mut self, slot_idx: usize) {
        self.brains.entry(slot_idx).or_default().sensory_cursor = self.sensory_sequence;
    }

    /// Clean up all per-bot state across manager, scheduler, blackboard, voice limiter, and brains.
    pub fn on_bot_removed(&mut self, slot_idx: usize) {
        self.manager.remove_bot_slot(slot_idx);
        self.scheduler.remove_bot(slot_idx);
        self.blackboard.release_all_for_bot(slot_idx);
        self.voice_limiter.forget_bot(slot_idx);
        self.brains.remove(&slot_idx);
        self.debug_bot_flags.remove(&slot_idx);
        self.mg42.forget_bot(slot_idx);
    }
}
